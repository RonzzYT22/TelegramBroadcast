pub mod listener;
pub mod login;

use crate::broadcast::control::{Control, RunState};
use crate::broadcast::engine::{recover_history_on_startup, Engine};
use crate::broadcast::report::{self, NotifyMsg};
use crate::config::{AccountConfig, RuntimeEnv};
use crate::models::{BlacklistFile, GroupsFile, HistoryFile, JobsFile, Settings};
use crate::scheduler;
use crate::storage::JsonStore;
use anyhow::Result;
use chrono::Utc;
use grammers_client::Client;
use grammers_session::types::PeerRef;
use std::io::IsTerminal;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use thiserror::Error;
use tokio::sync::{mpsc, watch, Notify};

const BACKOFF_BASE_SECS: u64 = 5;
const BACKOFF_MAX_SECS: u64 = 120;
const STABLE_RUN_RESET_SECS: u64 = 300;

#[derive(Debug, Error)]
pub enum WorkerError {
    #[error(
        "akun '{account}' belum login (session: {session_path}). Ketik `login {account}` di konsol (QR) atau `login otp {account}` untuk nomor + OTP."
    )]
    Unauthorized {
        account: String,
        session_path: String,
    },
    #[error(transparent)]
    Crash(#[from] anyhow::Error),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RestartAction {
    StopPermanent,
    RestartAfter(u64),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkerExit {
    Shutdown,
    Unauthorized,
}

pub fn decide_restart(err: &WorkerError, consecutive_failures: u32) -> RestartAction {
    match err {
        WorkerError::Unauthorized { .. } => RestartAction::StopPermanent,
        WorkerError::Crash(_) => {
            RestartAction::RestartAfter(backoff_delay_secs(consecutive_failures))
        }
    }
}

pub struct Ctx {
    pub name: String,
    pub client: Client,
    pub self_ref: PeerRef,
    pub control: Control,
    pub settings: JsonStore<Settings>,
    pub groups: JsonStore<GroupsFile>,
    pub blacklist: JsonStore<BlacklistFile>,
    pub jobs: JsonStore<JobsFile>,
    pub history: JsonStore<HistoryFile>,
    pub notify: mpsc::UnboundedSender<NotifyMsg>,
    pub active_run: Arc<AtomicBool>,
    pub schedule_wake: Arc<Notify>,
}

impl Ctx {
    #[allow(dead_code)]
    pub async fn open(
        name: String,
        account_dir: &Path,
        client: Client,
        self_ref: PeerRef,
        notify: mpsc::UnboundedSender<NotifyMsg>,
    ) -> Result<Self> {
        Ok(Self {
            name,
            client,
            self_ref,
            control: Control::new(),
            settings: JsonStore::open(account_dir.join("settings.json")).await?,
            groups: JsonStore::open(account_dir.join("groups.json")).await?,
            blacklist: JsonStore::open(account_dir.join("blacklist.json")).await?,
            jobs: JsonStore::open(account_dir.join("jobs.json")).await?,
            history: JsonStore::open(account_dir.join("history.json")).await?,
            notify,
            active_run: Arc::new(AtomicBool::new(false)),
            schedule_wake: Arc::new(Notify::new()),
        })
    }

    pub fn engine(&self) -> Engine {
        Engine {
            client: self.client.clone(),
            control: self.control.clone(),
            settings: self.settings.clone(),
            groups: self.groups.clone(),
            blacklist: self.blacklist.clone(),
            history: self.history.clone(),
            notify: self.notify.clone(),
            active_run: Arc::clone(&self.active_run),
        }
    }

    pub async fn flush_all(&self) {
        let results = [
            ("settings.json", self.settings.flush().await),
            ("groups.json", self.groups.flush().await),
            ("blacklist.json", self.blacklist.flush().await),
            ("jobs.json", self.jobs.flush().await),
            ("history.json", self.history.flush().await),
        ];
        for (file, res) in results {
            if let Err(e) = res {
                tracing::error!(account = %self.name, file, error = %e, "gagal flush JSON");
            }
        }
    }
}

pub fn format_startup_banner(use_ansi: bool) -> String {
    let art = [
        "    ____                             __  ______",
        "   / __ \\____  ____  ____ ____      \\ \\/ /_  __/",
        "  / /_/ / __ \\/ __ \\/_  //_  /       \\  / / /",
        " / _, _/ /_/ / / / / / /_ / /_       / / / /",
        "/_/ |_|\\____/_/ /_/ /___//___/      /_/ /_/",
    ]
    .join("\n");

    if use_ansi {
        format!(
            "\x1b[92m{art}\x1b[0m\n\x1b[1;91m[ CREATOR RONZZ YT ]\x1b[0m\n\x1b[3;95mTELEGRAM BROADCAST USERBOT\x1b[0m"
        )
    } else {
        format!("{art}\n[ CREATOR RONZZ YT ]\nTELEGRAM BROADCAST USERBOT")
    }
}

pub fn print_startup_banner_once(ready_announced: &AtomicBool) -> bool {
    if ready_announced
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_ok()
    {
        let use_ansi = std::io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none();
        println!("\n{}\n", format_startup_banner(use_ansi));
        true
    } else {
        false
    }
}

fn print_account_running(account: &str, display_name: &str, username: Option<&str>) {
    let use_ansi = std::io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none();
    let label = match username {
        Some(u) if !u.is_empty() => format!("{display_name} (@{u})"),
        _ => display_name.to_string(),
    };
    if use_ansi {
        println!("\x1b[96m[STATUS]\x1b[0m Akun \x1b[1m{account}\x1b[0m ({label}) -> \x1b[1;92mRUNNING\x1b[0m");
    } else {
        println!("[STATUS] Akun {account} ({label}) -> RUNNING");
    }
}

pub fn backoff_delay_secs(consecutive_failures: u32) -> u64 {
    let shift = consecutive_failures.saturating_sub(1).min(10);
    BACKOFF_BASE_SECS
        .saturating_mul(1u64 << shift)
        .min(BACKOFF_MAX_SECS)
}

pub async fn run_supervised(
    acc: AccountConfig,
    env: RuntimeEnv,
    mut shutdown: watch::Receiver<bool>,
    ready_announced: Arc<AtomicBool>,
) -> WorkerExit {
    let mut consecutive_failures = 0u32;

    loop {
        if *shutdown.borrow() {
            return WorkerExit::Shutdown;
        }

        let started = Instant::now();
        match run_worker(&acc, &env, shutdown.clone(), Arc::clone(&ready_announced)).await {
            Ok(()) => {
                tracing::info!(account = %acc.name, "worker berhenti rapi");
                return WorkerExit::Shutdown;
            }
            Err(err) => {
                if *shutdown.borrow() {
                    return WorkerExit::Shutdown;
                }
                if started.elapsed() >= Duration::from_secs(STABLE_RUN_RESET_SECS) {
                    consecutive_failures = 1;
                } else {
                    consecutive_failures = consecutive_failures.saturating_add(1);
                }

                match decide_restart(&err, consecutive_failures) {
                    RestartAction::StopPermanent => {
                        tracing::error!(account = %acc.name, "{err}");
                        return WorkerExit::Unauthorized;
                    }
                    RestartAction::RestartAfter(wait_secs) => {
                        tracing::error!(
                            account = %acc.name,
                            error = %err,
                            attempt = consecutive_failures,
                            retry_in_secs = wait_secs,
                            "worker crash, menjadwalkan restart"
                        );
                        tokio::select! {
                            _ = tokio::time::sleep(Duration::from_secs(wait_secs)) => {}
                            _ = shutdown.changed() => {
                                if *shutdown.borrow() {
                                    return WorkerExit::Shutdown;
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

pub async fn run_worker(
    acc: &AccountConfig,
    env: &RuntimeEnv,
    mut shutdown: watch::Receiver<bool>,
    ready_announced: Arc<AtomicBool>,
) -> std::result::Result<(), WorkerError> {
    let account_dir = env.account_dir(&acc.name);
    let session_path = account_dir.join("session.session");
    let (api_id, _) = env.resolve_credentials(acc);

    let login::ConnectedAccount {
        client,
        session: _,
        handle: _,
        updates,
        runner_handle,
    } = login::connect(api_id, &session_path).await?;

    let authorized = tokio::select! {
        res = client.is_authorized() => res.map_err(anyhow::Error::from)?,
        _ = shutdown.changed() => {
            client.disconnect();
            let _ = runner_handle.await;
            return Ok(());
        }
    };
    if !authorized {
        client.disconnect();
        let _ = runner_handle.await;
        return Err(WorkerError::Unauthorized {
            account: acc.name.clone(),
            session_path: session_path.display().to_string(),
        });
    }

    let me = tokio::select! {
        res = client.get_me() => res.map_err(anyhow::Error::from)?,
        _ = shutdown.changed() => {
            client.disconnect();
            let _ = runner_handle.await;
            return Ok(());
        }
    };
    let self_ref = match me.to_ref().await {
        Ok(Some(r)) => r,
        _ => me.id().to_ambient_ref(),
    };
    let settings_store = JsonStore::open(account_dir.join("settings.json")).await?;
    let (notify, notifier_handle) =
        report::spawn_notifier(client.clone(), self_ref, settings_store.clone());

    let ctx = Arc::new(Ctx {
        name: acc.name.clone(),
        client: client.clone(),
        self_ref,
        control: Control::new(),
        settings: settings_store,
        groups: JsonStore::open(account_dir.join("groups.json")).await?,
        blacklist: JsonStore::open(account_dir.join("blacklist.json")).await?,
        jobs: JsonStore::open(account_dir.join("jobs.json")).await?,
        history: JsonStore::open(account_dir.join("history.json")).await?,
        notify,
        active_run: Arc::new(AtomicBool::new(false)),
        schedule_wake: Arc::new(Notify::new()),
    });

    if let Ok(aborted) = ctx
        .history
        .update(|h| recover_history_on_startup(h, Utc::now()))
        .await
    {
        if aborted > 0 {
            tracing::warn!(
                account = %acc.name,
                aborted,
                "run yang terputus saat shutdown paksa ditandai aborted"
            );
        }
    }

    // Penanda tetap untuk egg Pterodactyl "Rust Generic" agar status panel berubah ke Running.
    if print_startup_banner_once(&ready_announced) {
        tracing::info!("Worker siap: {} (change this part)", acc.name);
    }
    let display_name = me.first_name().unwrap_or("Telegram User");
    print_account_running(&acc.name, display_name, me.username());

    let (worker_stop_tx, worker_stop_rx) = watch::channel(*shutdown.borrow());
    let scheduler_handle = tokio::spawn(scheduler::run_scheduler(Arc::clone(&ctx), worker_stop_rx));

    let listen_res = listener::listen(client.clone(), updates, Arc::clone(&ctx), shutdown).await;

    if ctx.active_run.load(Ordering::SeqCst) {
        ctx.control.set(RunState::Cancelled);
    }
    let _ = worker_stop_tx.send(true);
    let _ = tokio::time::timeout(Duration::from_secs(5), scheduler_handle).await;

    let wait_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while ctx.active_run.load(Ordering::SeqCst) && tokio::time::Instant::now() < wait_deadline {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    ctx.flush_all().await;
    drop(ctx);

    let _ = tokio::time::timeout(Duration::from_secs(2), notifier_handle).await;

    client.disconnect();
    let _ = runner_handle.await;
    listen_res.map_err(WorkerError::Crash)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_grows_exponentially_and_caps() {
        assert_eq!(backoff_delay_secs(1), 5);
        assert_eq!(backoff_delay_secs(2), 10);
        assert_eq!(backoff_delay_secs(3), 20);
        assert_eq!(backoff_delay_secs(4), 40);
        assert_eq!(backoff_delay_secs(5), 80);
        assert_eq!(backoff_delay_secs(6), 120);
        assert_eq!(backoff_delay_secs(20), 120);
    }

    #[test]
    fn unauthorized_stops_permanently_while_crash_restarts_with_backoff() {
        let unauth = WorkerError::Unauthorized {
            account: "akun1".into(),
            session_path: "data/akun1/session.session".into(),
        };
        assert_eq!(decide_restart(&unauth, 1), RestartAction::StopPermanent);
        assert_eq!(decide_restart(&unauth, 5), RestartAction::StopPermanent);

        let crash = WorkerError::Crash(anyhow::anyhow!("connection reset"));
        assert_eq!(decide_restart(&crash, 1), RestartAction::RestartAfter(5));
        assert_eq!(decide_restart(&crash, 3), RestartAction::RestartAfter(20));
        assert_eq!(decide_restart(&crash, 10), RestartAction::RestartAfter(120));
    }

    #[test]
    fn startup_banner_contains_creator_and_respects_ansi() {
        let plain = format_startup_banner(false);
        assert!(plain.contains("[ CREATOR RONZZ YT ]"));
        assert!(plain.contains("TELEGRAM BROADCAST USERBOT"));
        assert!(!plain.contains("\x1b["));

        let colored = format_startup_banner(true);
        assert!(colored.contains("\x1b[92m"));
        assert!(colored.contains("[ CREATOR RONZZ YT ]"));
    }
}
