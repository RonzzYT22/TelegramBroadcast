use anyhow::{Context, Result};
use serde::{de::DeserializeOwned, Serialize};
use std::{path::PathBuf, sync::Arc};
use tokio::{fs, io::AsyncWriteExt, sync::Mutex};

pub struct JsonStore<T> {
    path: PathBuf,
    data: Arc<Mutex<T>>,
}

impl<T> Clone for JsonStore<T> {
    fn clone(&self) -> Self {
        Self {
            path: self.path.clone(),
            data: self.data.clone(),
        }
    }
}

impl<T: Serialize + DeserializeOwned + Default + Send> JsonStore<T> {
    pub async fn open(path: impl Into<PathBuf>) -> Result<Self> {
        let path = path.into();
        let (data, created) = match fs::read(&path).await {
            Ok(bytes) => {
                let parsed = serde_json::from_slice(&bytes)
                    .with_context(|| format!("JSON korup di {}", path.display()))?;
                (parsed, false)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (T::default(), true),
            Err(e) => {
                return Err(e).with_context(|| format!("gagal membaca {}", path.display()));
            }
        };

        let store = Self {
            path,
            data: Arc::new(Mutex::new(data)),
        };
        if created {
            store.flush().await?;
        }
        Ok(store)
    }

    pub async fn read<R>(&self, f: impl FnOnce(&T) -> R) -> R {
        let guard = self.data.lock().await;
        f(&guard)
    }

    pub async fn update<R>(&self, f: impl FnOnce(&mut T) -> R) -> Result<R> {
        let mut guard = self.data.lock().await;
        let out = f(&mut guard);
        Self::write_atomic(&self.path, &*guard).await?;
        Ok(out)
    }

    pub async fn flush(&self) -> Result<()> {
        let guard = self.data.lock().await;
        Self::write_atomic(&self.path, &*guard).await
    }

    async fn write_atomic(path: &PathBuf, value: &T) -> Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .await
                .with_context(|| format!("gagal membuat direktori {}", parent.display()))?;
        }
        let tmp = path.with_extension("json.tmp");
        let bytes = serde_json::to_vec_pretty(value)?;
        let mut file = fs::File::create(&tmp)
            .await
            .with_context(|| format!("gagal membuat temp file {}", tmp.display()))?;
        file.write_all(&bytes)
            .await
            .with_context(|| format!("gagal menulis temp file {}", tmp.display()))?;
        file.sync_all()
            .await
            .with_context(|| format!("gagal sync temp file {}", tmp.display()))?;
        drop(file);
        fs::rename(&tmp, path)
            .await
            .with_context(|| format!("gagal rename ke {}", path.display()))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::Settings;

    fn temp_path(name: &str) -> PathBuf {
        let mut p = std::env::temp_dir();
        p.push(format!(
            "tg_broadcast_test_{}_{}_{}.json",
            name,
            std::process::id(),
            rand::random::<u64>()
        ));
        p
    }

    #[tokio::test]
    async fn creates_default_when_missing() {
        let path = temp_path("missing");
        let store = JsonStore::<Settings>::open(&path).await.unwrap();
        let st = store.read(|s| s.clone()).await;
        assert_eq!(st, Settings::default());
        assert!(path.exists());
        let _ = fs::remove_file(&path).await;
    }

    #[tokio::test]
    async fn updates_and_reloads_atomically() {
        let path = temp_path("update");
        let store = JsonStore::<Settings>::open(&path).await.unwrap();
        store
            .update(|s| {
                s.delay_min_secs = 5;
                s.delay_max_secs = 12;
            })
            .await
            .unwrap();

        let reloaded = JsonStore::<Settings>::open(&path).await.unwrap();
        let st = reloaded.read(|s| s.clone()).await;
        assert_eq!(st.delay_min_secs, 5);
        assert_eq!(st.delay_max_secs, 12);
        assert!(!path.with_extension("json.tmp").exists());
        let _ = fs::remove_file(&path).await;
    }

    #[tokio::test]
    async fn rejects_corrupt_json_without_overwriting() {
        let path = temp_path("corrupt");
        fs::write(&path, b"{invalid json").await.unwrap();
        let err = JsonStore::<Settings>::open(&path).await;
        assert!(err.is_err());
        let raw = fs::read_to_string(&path).await.unwrap();
        assert_eq!(raw, "{invalid json");
        let _ = fs::remove_file(&path).await;
    }
}
