mod account;
mod broadcast;
mod commands;
mod config;
mod errors;
mod groups;
mod models;
mod scheduler;
mod storage;
mod ui;

use account::login::{self, ConsoleCmd, LoginOutcome};
use account::WorkerExit;
use anyhow::{bail, Result};
use clap::{Parser, Subcommand};
use std::collections::HashSet;
use std::io::IsTerminal;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinSet;

#[derive(Parser)]
#[command(name = "tg-broadcast", about = "Telegram broadcast userbot")]
struct Cli {
    #[arg(long, default_value = "config.toml")]
    config: String,

    #[command(subcommand)]
    cmd: Option<Sub>,
}

#[derive(Subcommand)]
enum Sub {
    Login {
        account: String,
        #[arg(long)]
        otp: bool,
    },
    Run,
}

#[tokio::main]
async fn main() -> Result<()> {
    dotenvy::dotenv().ok();
    let use_ansi = std::io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none();
    tracing_subscriber::fmt()
        .with_ansi(use_ansi)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("tg_broadcast=info,warn")),
        )
        .init();

    let cli = Cli::parse();
    let mut cfg = config::load(&cli.config)?;
    let env = config::RuntimeEnv::from_env()?;

    match cli.cmd.unwrap_or(Sub::Run) {
        Sub::Login { account, otp } => {
            let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
            let sig_task = tokio::spawn(async move {
                wait_for_shutdown_signal().await;
                let _ = shutdown_tx.send(true);
            });
            let mut console_rx = login::spawn_stdin_reader();
            let mut target = account;
            let mut force_otp = otp;

            loop {
                config::validate_account_name(&target)?;
                let (api_id, api_hash) = resolve_account_credentials(&cfg, &env, &target);
                let session_path = env.account_dir(&target).join("session.session");
                let conn = login::connect(api_id, &session_path).await?;
                let res = login::qr_or_otp_login(
                    &conn,
                    &target,
                    api_id,
                    &api_hash,
                    force_otp,
                    &mut console_rx,
                    &mut shutdown_rx,
                )
                .await;
                conn.disconnect().await;

                match res? {
                    LoginOutcome::Authorized => {
                        let _ = config::upsert_account(&cli.config, &target);
                        break;
                    }
                    LoginOutcome::Cancelled => break,
                    LoginOutcome::SwitchAccount { name, force_otp: f } => {
                        target = name;
                        force_otp = f;
                    }
                }
            }
            sig_task.abort();
        }
        Sub::Run => {
            let enabled = config::select_enabled_accounts(&cfg.accounts);
            let (shutdown_tx, shutdown_rx) = watch::channel(false);
            let ready_announced = Arc::new(AtomicBool::new(false));
            let mut workers: JoinSet<(String, WorkerExit)> = JoinSet::new();
            let mut active_accounts: HashSet<String> = HashSet::new();

            for acc in enabled {
                spawn_worker(
                    acc,
                    &env,
                    &shutdown_rx,
                    &ready_announced,
                    &mut workers,
                    &mut active_accounts,
                );
            }

            let mut console_rx = login::spawn_stdin_reader();
            let mut stdin_closed = false;

            let shutdown_signal = wait_for_shutdown_signal();
            tokio::pin!(shutdown_signal);

            // Jika tidak ada akun aktif di config.toml, langsung buka QR login untuk akun1.
            if workers.is_empty() {
                announce_ready_for_qr(&ready_announced, "akun1");
                let mut login_shutdown = shutdown_rx.clone();
                tokio::select! {
                    _ = &mut shutdown_signal => {
                        let _ = shutdown_tx.send(true);
                        return Ok(());
                    }
                    _ = run_console_login_flow(
                        &cli.config,
                        &mut cfg,
                        &env,
                        "akun1".to_string(),
                        false,
                        &mut console_rx,
                        &mut login_shutdown,
                        &shutdown_rx,
                        &ready_announced,
                        &mut workers,
                        &mut active_accounts,
                    ) => {}
                }
            }

            loop {
                tokio::select! {
                    _ = &mut shutdown_signal => {
                        tracing::info!("sinyal berhenti diterima, menutup semua worker");
                        let _ = shutdown_tx.send(true);
                        drain_workers(&mut workers).await;
                        break;
                    }
                    joined = workers.join_next(), if !workers.is_empty() => {
                        match joined {
                            Some(Ok((name, WorkerExit::Unauthorized))) => {
                                active_accounts.remove(&name);
                                if workers.is_empty() {
                                    announce_ready_for_qr(&ready_announced, &name);
                                    let mut login_shutdown = shutdown_rx.clone();
                                    tokio::select! {
                                        _ = &mut shutdown_signal => {
                                            tracing::info!("sinyal berhenti diterima saat menunggu login");
                                            let _ = shutdown_tx.send(true);
                                            drain_workers(&mut workers).await;
                                            break;
                                        }
                                        _ = run_console_login_flow(
                                            &cli.config,
                                            &mut cfg,
                                            &env,
                                            name,
                                            false,
                                            &mut console_rx,
                                            &mut login_shutdown,
                                            &shutdown_rx,
                                            &ready_announced,
                                            &mut workers,
                                            &mut active_accounts,
                                        ) => {}
                                    }
                                }
                            }
                            Some(Ok((name, WorkerExit::Shutdown))) => {
                                active_accounts.remove(&name);
                                if *shutdown_rx.borrow() && workers.is_empty() {
                                    break;
                                }
                            }
                            Some(Err(e)) => {
                                tracing::error!(error = %e, "task worker panic");
                                if workers.is_empty() {
                                    bail!("semua worker berhenti akibat error");
                                }
                            }
                            None => {}
                        }
                    }
                    maybe_line = console_rx.recv(), if !stdin_closed => {
                        match maybe_line {
                            None => {
                                stdin_closed = true;
                                if workers.is_empty() {
                                    bail!("tidak ada akun terhubung dan input konsol ditutup");
                                }
                            }
                            Some(line) => {
                                match login::parse_console_command(&line) {
                                    ConsoleCmd::Empty => {}
                                    ConsoleCmd::Help => print_console_help(),
                                    ConsoleCmd::Login { account, force_otp } => {
                                        let mut login_shutdown = shutdown_rx.clone();
                                        tokio::select! {
                                            _ = &mut shutdown_signal => {
                                                tracing::info!("sinyal berhenti diterima saat login konsol");
                                                let _ = shutdown_tx.send(true);
                                                drain_workers(&mut workers).await;
                                                break;
                                            }
                                            _ = run_console_login_flow(
                                                &cli.config,
                                                &mut cfg,
                                                &env,
                                                account,
                                                force_otp,
                                                &mut console_rx,
                                                &mut login_shutdown,
                                                &shutdown_rx,
                                                &ready_announced,
                                                &mut workers,
                                                &mut active_accounts,
                                            ) => {}
                                        }
                                    }
                                    ConsoleCmd::Unknown(cmd) => {
                                        println!(
                                            "Perintah konsol tidak dikenal: '{cmd}'. Ketik 'login <nama_akun>' (QR), 'login otp <nama_akun>' (OTP), atau 'help'."
                                        );
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

fn resolve_account_credentials(
    cfg: &config::AppConfig,
    env: &config::RuntimeEnv,
    account: &str,
) -> (i32, String) {
    match cfg.accounts.iter().find(|a| a.name == account) {
        Some(acc) => env.resolve_credentials(acc),
        None => (env.api_id, env.api_hash.clone()),
    }
}

fn spawn_worker(
    acc: config::AccountConfig,
    env: &config::RuntimeEnv,
    shutdown_rx: &watch::Receiver<bool>,
    ready_announced: &Arc<AtomicBool>,
    workers: &mut JoinSet<(String, WorkerExit)>,
    active_accounts: &mut HashSet<String>,
) {
    let name = acc.name.clone();
    active_accounts.insert(name.clone());
    let env_clone = env.clone();
    let rx = shutdown_rx.clone();
    let ready = Arc::clone(ready_announced);
    workers.spawn(async move {
        let exit = account::run_supervised(acc, env_clone, rx, ready).await;
        (name, exit)
    });
}

fn announce_ready_for_qr(ready_announced: &Arc<AtomicBool>, account: &str) {
    if account::print_startup_banner_once(ready_announced) {
        tracing::info!(
            "Belum ada akun terhubung, menunggu login QR '{account}' (change this part)"
        );
    }
}

fn print_console_help() {
    println!("Perintah konsol:");
    println!("  login <nama_akun>      - tambah/login akun via QR (default)");
    println!("  login otp <nama_akun>  - tambah/login akun via nomor telepon + OTP");
    println!("  otp                    - pindah ke nomor + OTP saat QR sedang tampil");
    println!("  batal                  - batalkan proses login yang sedang berjalan");
}

#[allow(clippy::too_many_arguments)]
async fn run_console_login_flow(
    config_path: &str,
    cfg: &mut config::AppConfig,
    env: &config::RuntimeEnv,
    initial_account: String,
    initial_force_otp: bool,
    console_rx: &mut mpsc::UnboundedReceiver<String>,
    login_shutdown: &mut watch::Receiver<bool>,
    worker_shutdown: &watch::Receiver<bool>,
    ready_announced: &Arc<AtomicBool>,
    workers: &mut JoinSet<(String, WorkerExit)>,
    active_accounts: &mut HashSet<String>,
) {
    let mut target = initial_account;
    let mut force_otp = initial_force_otp;

    loop {
        if let Err(e) = config::validate_account_name(&target) {
            println!("Gagal: {e}");
            return;
        }
        if active_accounts.contains(&target) {
            println!("Akun '{target}' sudah berjalan.");
            return;
        }

        let (api_id, api_hash) = resolve_account_credentials(cfg, env, &target);
        let session_path = env.account_dir(&target).join("session.session");
        let conn = match login::connect(api_id, &session_path).await {
            Ok(c) => c,
            Err(e) => {
                tracing::error!(account = %target, error = %e, "gagal membuka koneksi login");
                println!("Gagal membuka koneksi login untuk '{target}': {e}");
                return;
            }
        };

        let res = login::qr_or_otp_login(
            &conn,
            &target,
            api_id,
            &api_hash,
            force_otp,
            console_rx,
            login_shutdown,
        )
        .await;
        conn.disconnect().await;

        match res {
            Ok(LoginOutcome::Authorized) => match config::upsert_account(config_path, &target) {
                Ok(acc) => {
                    if let Ok(reloaded) = config::load(config_path) {
                        *cfg = reloaded;
                    }
                    spawn_worker(
                        acc,
                        env,
                        worker_shutdown,
                        ready_announced,
                        workers,
                        active_accounts,
                    );
                    println!("Worker untuk '{target}' mulai berjalan.");
                    return;
                }
                Err(e) => {
                    tracing::error!(account = %target, error = %e, "gagal menyimpan akun ke config.toml");
                    println!("Login '{target}' berhasil, tetapi gagal menulis {config_path}: {e}");
                    return;
                }
            },
            Ok(LoginOutcome::Cancelled) => {
                if workers.is_empty() {
                    println!(
                        "Belum ada akun aktif. Ketik 'login <nama_akun>' untuk QR atau 'login otp <nama_akun>' untuk OTP."
                    );
                }
                return;
            }
            Ok(LoginOutcome::SwitchAccount { name, force_otp: f }) => {
                target = name;
                force_otp = f;
            }
            Err(e) => {
                tracing::error!(account = %target, error = %e, "proses login gagal");
                println!(
                    "Login '{target}' gagal: {e}. Ketik 'login {target}' (QR) atau 'login otp {target}' untuk mencoba lagi."
                );
                return;
            }
        }
    }
}

async fn drain_workers(workers: &mut JoinSet<(String, WorkerExit)>) {
    let drain = async { while workers.join_next().await.is_some() {} };
    if tokio::time::timeout(Duration::from_secs(10), drain)
        .await
        .is_err()
    {
        tracing::warn!("timeout menunggu sebagian worker berhenti");
    }
}

async fn wait_for_shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };

    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut sig) => {
                sig.recv().await;
            }
            Err(_) => std::future::pending::<()>().await,
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {}
        _ = terminate => {}
    }
}
