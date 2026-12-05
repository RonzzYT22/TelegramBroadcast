use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct AppConfig {
    #[serde(default)]
    pub accounts: Vec<AccountConfig>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct AccountConfig {
    pub name: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub api_id: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub api_hash: Option<String>,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone)]
pub struct RuntimeEnv {
    pub api_id: i32,
    pub api_hash: String,
    pub data_dir: PathBuf,
}

impl RuntimeEnv {
    pub fn from_env() -> Result<Self> {
        let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        let env_path = cwd.join(".env");

        let api_id: i32 = std::env::var("TG_API_ID")
            .with_context(|| {
                format!(
                    "TG_API_ID tidak ditemukan di environment atau file {}",
                    env_path.display()
                )
            })?
            .trim()
            .parse()
            .context("TG_API_ID harus berupa angka integer")?;

        let api_hash = std::env::var("TG_API_HASH")
            .with_context(|| {
                format!(
                    "TG_API_HASH tidak ditemukan di environment atau file {}",
                    env_path.display()
                )
            })?
            .trim()
            .to_string();

        if api_hash.is_empty() {
            bail!(
                "TG_API_HASH tidak boleh kosong (periksa {})",
                env_path.display()
            );
        }

        let data_dir = std::env::var("DATA_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|_| PathBuf::from("data"));

        Ok(Self {
            api_id,
            api_hash,
            data_dir,
        })
    }

    pub fn account_dir(&self, account_name: &str) -> PathBuf {
        self.data_dir.join(account_name)
    }

    pub fn resolve_credentials(&self, acc: &AccountConfig) -> (i32, String) {
        let api_id = acc.api_id.unwrap_or(self.api_id);
        let api_hash = acc
            .api_hash
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .map(String::from)
            .unwrap_or_else(|| self.api_hash.clone());
        (api_id, api_hash)
    }
}

pub fn load(path: impl AsRef<Path>) -> Result<AppConfig> {
    let path = path.as_ref();
    let raw = std::fs::read_to_string(path)
        .with_context(|| format!("gagal membaca {}", path.display()))?;
    let cfg: AppConfig =
        toml::from_str(&raw).with_context(|| format!("format TOML salah di {}", path.display()))?;
    for acc in &cfg.accounts {
        validate_account_name(&acc.name)?;
    }
    Ok(cfg)
}

pub fn select_enabled_accounts(accounts: &[AccountConfig]) -> Vec<AccountConfig> {
    accounts.iter().filter(|a| a.enabled).cloned().collect()
}

pub fn validate_account_name(name: &str) -> Result<()> {
    if name.trim().is_empty()
        || name.contains('/')
        || name.contains('\\')
        || name.contains("..")
        || name.chars().any(char::is_whitespace)
    {
        bail!("nama akun tidak valid: {:?}", name);
    }
    Ok(())
}

pub fn upsert_account(path: impl AsRef<Path>, name: &str) -> Result<AccountConfig> {
    validate_account_name(name)?;
    let path = path.as_ref();
    let mut cfg = if path.exists() {
        load(path)?
    } else {
        AppConfig {
            accounts: Vec::new(),
        }
    };

    let account = if let Some(existing) = cfg.accounts.iter_mut().find(|a| a.name == name) {
        existing.enabled = true;
        existing.clone()
    } else {
        let acc = AccountConfig {
            name: name.to_string(),
            enabled: true,
            api_id: None,
            api_hash: None,
        };
        cfg.accounts.push(acc.clone());
        acc
    };

    let serialized = toml::to_string_pretty(&cfg).context("gagal serialisasi config.toml")?;
    let tmp_path = path.with_extension("toml.tmp");
    let mut file = std::fs::File::create(&tmp_path)
        .with_context(|| format!("gagal membuat file sementara {}", tmp_path.display()))?;
    file.write_all(serialized.as_bytes())
        .with_context(|| format!("gagal menulis {}", tmp_path.display()))?;
    file.sync_all()
        .with_context(|| format!("gagal sync {}", tmp_path.display()))?;
    drop(file);
    std::fs::rename(&tmp_path, path)
        .with_context(|| format!("gagal menyimpan {}", path.display()))?;

    Ok(account)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selects_only_enabled_accounts() {
        let accounts = vec![
            AccountConfig {
                name: "akun1".into(),
                enabled: true,
                api_id: None,
                api_hash: None,
            },
            AccountConfig {
                name: "akun2".into(),
                enabled: false,
                api_id: None,
                api_hash: None,
            },
            AccountConfig {
                name: "akun3".into(),
                enabled: true,
                api_id: Some(999),
                api_hash: Some("hash".into()),
            },
        ];

        let enabled = select_enabled_accounts(&accounts);
        let names: Vec<&str> = enabled.iter().map(|a| a.name.as_str()).collect();
        assert_eq!(names, vec!["akun1", "akun3"]);
    }

    #[test]
    fn upsert_account_adds_and_enables_atomically() {
        let dir = std::env::temp_dir().join(format!("tg_cfg_test_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("config.toml");
        std::fs::write(&path, "[[accounts]]\nname = \"akun1\"\nenabled = false\n").unwrap();

        let a1 = upsert_account(&path, "akun1").unwrap();
        assert!(a1.enabled);
        let a2 = upsert_account(&path, "akun2").unwrap();
        assert_eq!(a2.name, "akun2");
        assert!(a2.enabled);

        let loaded = load(&path).unwrap();
        assert_eq!(loaded.accounts.len(), 2);
        assert!(loaded.accounts.iter().all(|a| a.enabled));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
