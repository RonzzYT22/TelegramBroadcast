use anyhow::{bail, Context, Result};
use grammers_client::{client::PasswordToken, Client, InvocationError, SignInError};
use grammers_mtsender::{SenderPool, SenderPoolHandle};
use grammers_session::{
    storages::SqliteSession,
    types::{PeerAuth, PeerInfo, UpdateState, UpdatesState},
    updates::UpdatesLike,
    Session,
};
use grammers_tl_types as tl;
use qrcode::{render::unicode::Dense1x2, QrCode};
use std::io::{self, BufRead, Write};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;

const QR_POLL_INTERVAL: Duration = Duration::from_secs(2);
const MAX_2FA_ATTEMPTS: usize = 3;

pub struct ConnectedAccount {
    pub client: Client,
    pub session: Arc<SqliteSession>,
    pub handle: SenderPoolHandle,
    pub updates: mpsc::Receiver<UpdatesLike>,
    pub runner_handle: JoinHandle<()>,
}

impl ConnectedAccount {
    pub async fn disconnect(self) {
        self.client.disconnect();
        let _ = self.runner_handle.await;
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConsoleCmd {
    Login { account: String, force_otp: bool },
    Help,
    Empty,
    Unknown(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoginOutcome {
    Authorized,
    Cancelled,
    SwitchAccount { name: String, force_otp: bool },
}

pub fn parse_console_command(line: &str) -> ConsoleCmd {
    let parts: Vec<&str> = line.split_whitespace().collect();
    match parts.as_slice() {
        [] => ConsoleCmd::Empty,
        ["help"] | ["?"] => ConsoleCmd::Help,
        ["login", account] => ConsoleCmd::Login {
            account: (*account).to_string(),
            force_otp: false,
        },
        ["login", "otp", account] | ["login", "--otp", account] | ["login", account, "otp"] => {
            ConsoleCmd::Login {
                account: (*account).to_string(),
                force_otp: true,
            }
        }
        _ => ConsoleCmd::Unknown(line.trim().to_string()),
    }
}

pub fn spawn_stdin_reader() -> mpsc::UnboundedReceiver<String> {
    let (tx, rx) = mpsc::unbounded_channel();
    // Pakai OS thread terpisah agar read_line yang memblokir tidak menahan shutdown Tokio runtime.
    std::thread::spawn(move || {
        let stdin = io::stdin();
        let mut locked = stdin.lock();
        let mut line = String::new();
        loop {
            line.clear();
            match locked.read_line(&mut line) {
                Ok(0) => break,
                Ok(_) => {
                    if tx.send(line.trim().to_string()).is_err() {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
    });
    rx
}

pub async fn connect(api_id: i32, session_path: &Path) -> Result<ConnectedAccount> {
    if let Some(parent) = session_path.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .with_context(|| format!("gagal membuat direktori {}", parent.display()))?;
    }

    let session = Arc::new(
        SqliteSession::open(session_path)
            .await
            .with_context(|| format!("gagal membuka session {}", session_path.display()))?,
    );
    let pool = SenderPool::new(Arc::clone(&session), api_id);
    let handle = pool.handle.thin.clone();
    let client = Client::new(pool.handle);
    let updates = pool.updates;
    let runner_handle = tokio::spawn(pool.runner.run());

    Ok(ConnectedAccount {
        client,
        session,
        handle,
        updates,
        runner_handle,
    })
}

pub async fn qr_or_otp_login(
    conn: &ConnectedAccount,
    account: &str,
    api_id: i32,
    api_hash: &str,
    force_otp: bool,
    console_rx: &mut mpsc::UnboundedReceiver<String>,
    shutdown: &mut watch::Receiver<bool>,
) -> Result<LoginOutcome> {
    if conn.client.is_authorized().await? {
        println!("Akun '{account}' sudah login.");
        return Ok(LoginOutcome::Authorized);
    }

    if force_otp {
        return otp_login_via_channel(&conn.client, account, api_hash, console_rx, shutdown).await;
    }

    let mut last_token: Option<Vec<u8>> = None;

    loop {
        if *shutdown.borrow() {
            return Ok(LoginOutcome::Cancelled);
        }

        let export_req = tl::functions::auth::ExportLoginToken {
            api_id,
            api_hash: api_hash.to_string(),
            except_ids: Vec::new(),
        };

        let result = tokio::select! {
            res = conn.client.invoke(&export_req) => res,
            _ = shutdown.changed() => {
                if *shutdown.borrow() {
                    return Ok(LoginOutcome::Cancelled);
                }
                continue;
            }
        };

        match result {
            Ok(tl::enums::auth::LoginToken::Token(tok)) => {
                if last_token.as_deref() != Some(tok.token.as_slice()) {
                    let url = format!("tg://login?token={}", base64url_nopad(&tok.token));
                    let qr_art = render_qr_terminal(&url)?;
                    println!();
                    println!("=== Login QR untuk akun '{account}' ===");
                    println!("{qr_art}");
                    println!("Link QR: {url}");
                    println!("Scan di Telegram HP: Settings > Devices > Link Desktop Device");
                    println!(
                        "Opsi ke-2: ketik 'otp' untuk login nomor + OTP, atau 'batal' untuk batal."
                    );
                    println!();
                    let _ = io::stdout().flush();
                    last_token = Some(tok.token);
                }

                let sleep = tokio::time::sleep(QR_POLL_INTERVAL);
                tokio::pin!(sleep);
                loop {
                    tokio::select! {
                        _ = &mut sleep => break,
                        _ = shutdown.changed() => {
                            if *shutdown.borrow() {
                                return Ok(LoginOutcome::Cancelled);
                            }
                        }
                        maybe_line = console_rx.recv() => {
                            match maybe_line {
                                None => {
                                    // Stdin ditutup (mis. container non-interaktif); tetap tunggu scan QR.
                                    (&mut sleep).await;
                                    break;
                                }
                                Some(line) => {
                                    let trimmed = line.trim();
                                    if trimmed.is_empty() {
                                        continue;
                                    }
                                    if trimmed.eq_ignore_ascii_case("otp") {
                                        println!("Beralih ke login nomor telepon + OTP untuk '{account}'...");
                                        return otp_login_via_channel(
                                            &conn.client,
                                            account,
                                            api_hash,
                                            console_rx,
                                            shutdown,
                                        )
                                        .await;
                                    }
                                    if trimmed.eq_ignore_ascii_case("batal")
                                        || trimmed.eq_ignore_ascii_case("cancel")
                                    {
                                        println!("Login akun '{account}' dibatalkan.");
                                        return Ok(LoginOutcome::Cancelled);
                                    }
                                    if let ConsoleCmd::Login { account: next, force_otp } =
                                        parse_console_command(trimmed)
                                    {
                                        return Ok(LoginOutcome::SwitchAccount {
                                            name: next,
                                            force_otp,
                                        });
                                    }
                                    println!(
                                        "Menunggu scan QR '{account}'. Ketik 'otp' untuk nomor + OTP, atau 'batal'."
                                    );
                                }
                            }
                        }
                    }
                }
            }
            Ok(tl::enums::auth::LoginToken::MigrateTo(migrate)) => {
                let old_dc = conn
                    .session
                    .home_dc_id()
                    .map_err(|e| anyhow::anyhow!("gagal membaca home DC: {e}"))?;
                conn.handle.disconnect_from_dc(old_dc);
                conn.session
                    .set_home_dc_id(migrate.dc_id)
                    .await
                    .map_err(|e| anyhow::anyhow!("gagal pindah ke DC {}: {e}", migrate.dc_id))?;

                let import_req = tl::functions::auth::ImportLoginToken {
                    token: migrate.token,
                };
                match conn.client.invoke(&import_req).await {
                    Ok(tl::enums::auth::LoginToken::Success(s)) => {
                        finalize_qr_login(conn, s.authorization).await?;
                        println!("Login QR berhasil untuk '{account}', session tersimpan.");
                        return Ok(LoginOutcome::Authorized);
                    }
                    Ok(tl::enums::auth::LoginToken::Token(_)) => {
                        last_token = None;
                    }
                    Ok(tl::enums::auth::LoginToken::MigrateTo(_)) => {
                        bail!("Telegram meminta migrasi DC berulang saat login QR");
                    }
                    Err(InvocationError::Rpc(err)) if err.name == "SESSION_PASSWORD_NEEDED" => {
                        return complete_2fa_login(&conn.client, account, console_rx, shutdown)
                            .await;
                    }
                    Err(e) => {
                        return Err(anyhow::Error::from(e))
                            .context("gagal import login token setelah migrasi DC");
                    }
                }
            }
            Ok(tl::enums::auth::LoginToken::Success(s)) => {
                finalize_qr_login(conn, s.authorization).await?;
                println!("Login QR berhasil untuk '{account}', session tersimpan.");
                return Ok(LoginOutcome::Authorized);
            }
            Err(InvocationError::Rpc(err)) if err.name == "SESSION_PASSWORD_NEEDED" => {
                return complete_2fa_login(&conn.client, account, console_rx, shutdown).await;
            }
            Err(InvocationError::Rpc(err)) if err.name == "AUTH_TOKEN_EXPIRED" => {
                last_token = None;
            }
            Err(e) => {
                return Err(anyhow::Error::from(e)).context("gagal membuat QR login token");
            }
        }
    }
}

async fn finalize_qr_login(
    conn: &ConnectedAccount,
    auth: tl::enums::auth::Authorization,
) -> Result<()> {
    let auth = match auth {
        tl::enums::auth::Authorization::Authorization(a) => a,
        tl::enums::auth::Authorization::SignUpRequired(_) => {
            bail!("akun belum terdaftar di Telegram; daftar lewat aplikasi resmi terlebih dahulu")
        }
    };

    let update_state = conn
        .client
        .invoke(&tl::functions::updates::GetState {})
        .await
        .ok();

    if let tl::enums::User::User(user) = auth.user {
        let _ = conn
            .session
            .cache_peer(PeerInfo::User {
                id: user.id,
                auth: user.access_hash.map(PeerAuth::from_hash),
                bot: Some(user.bot),
                is_self: Some(true),
            })
            .await;
    }

    if let Some(tl::enums::updates::State::State(state)) = update_state {
        let _ = conn
            .session
            .set_update_state(UpdateState::All(UpdatesState {
                pts: state.pts,
                qts: state.qts,
                date: state.date,
                seq: state.seq,
                channels: Vec::new(),
            }))
            .await;
    }

    let _ = conn
        .client
        .get_me()
        .await
        .context("verifikasi akun setelah login QR gagal")?;
    Ok(())
}

async fn complete_2fa_login(
    client: &Client,
    account: &str,
    console_rx: &mut mpsc::UnboundedReceiver<String>,
    shutdown: &mut watch::Receiver<bool>,
) -> Result<LoginOutcome> {
    let tl::enums::account::Password::Password(pw_info) = client
        .invoke(&tl::functions::account::GetPassword {})
        .await
        .context("gagal mengambil informasi 2FA")?;
    let mut pw_token = PasswordToken::new(pw_info);

    for attempt in 1..=MAX_2FA_ATTEMPTS {
        let hint = pw_token.hint().unwrap_or("-").to_string();
        let Some(pw) = prompt_via_channel(
            &format!("Password 2FA '{account}' (hint: {hint}, atau ketik 'batal'): "),
            console_rx,
            shutdown,
        )
        .await?
        else {
            return Ok(LoginOutcome::Cancelled);
        };

        match client.check_password(pw_token, pw.as_bytes()).await {
            Ok(_) => {
                println!("Login berhasil untuk '{account}', session tersimpan.");
                return Ok(LoginOutcome::Authorized);
            }
            Err(SignInError::InvalidPassword(next_token)) => {
                if attempt == MAX_2FA_ATTEMPTS {
                    bail!("password 2FA salah ({MAX_2FA_ATTEMPTS}x)");
                }
                println!("Password 2FA salah, coba lagi ({attempt}/{MAX_2FA_ATTEMPTS}).");
                pw_token = next_token;
            }
            Err(SignInError::Other(e)) => bail!("verifikasi 2FA gagal: {e}"),
            Err(e) => bail!("verifikasi 2FA gagal: {e}"),
        }
    }

    bail!("verifikasi 2FA gagal")
}

pub async fn otp_login_via_channel(
    client: &Client,
    account: &str,
    api_hash: &str,
    console_rx: &mut mpsc::UnboundedReceiver<String>,
    shutdown: &mut watch::Receiver<bool>,
) -> Result<LoginOutcome> {
    if client.is_authorized().await? {
        println!("Akun '{account}' sudah login.");
        return Ok(LoginOutcome::Authorized);
    }

    let Some(phone) = prompt_via_channel(
        &format!("Nomor telepon '{account}' (format +62..., atau ketik 'batal'): "),
        console_rx,
        shutdown,
    )
    .await?
    else {
        return Ok(LoginOutcome::Cancelled);
    };

    let token = client
        .request_login_code(&phone, api_hash)
        .await
        .context("gagal meminta kode OTP")?;

    let Some(code) = prompt_via_channel(
        &format!("Kode OTP '{account}' (atau ketik 'batal'): "),
        console_rx,
        shutdown,
    )
    .await?
    else {
        return Ok(LoginOutcome::Cancelled);
    };

    match client.sign_in(&token, &code).await {
        Ok(_) => {
            println!("Login berhasil untuk '{account}', session tersimpan.");
            Ok(LoginOutcome::Authorized)
        }
        Err(SignInError::PasswordRequired(mut pw_token)) => {
            for attempt in 1..=MAX_2FA_ATTEMPTS {
                let hint = pw_token.hint().unwrap_or("-").to_string();
                let Some(pw) = prompt_via_channel(
                    &format!("Password 2FA '{account}' (hint: {hint}, atau ketik 'batal'): "),
                    console_rx,
                    shutdown,
                )
                .await?
                else {
                    return Ok(LoginOutcome::Cancelled);
                };

                match client.check_password(pw_token, pw.as_bytes()).await {
                    Ok(_) => {
                        println!("Login berhasil untuk '{account}', session tersimpan.");
                        return Ok(LoginOutcome::Authorized);
                    }
                    Err(SignInError::InvalidPassword(next_token)) => {
                        if attempt == MAX_2FA_ATTEMPTS {
                            bail!("password 2FA salah ({MAX_2FA_ATTEMPTS}x)");
                        }
                        println!("Password 2FA salah, coba lagi ({attempt}/{MAX_2FA_ATTEMPTS}).");
                        pw_token = next_token;
                    }
                    Err(e) => bail!("verifikasi password 2FA gagal: {e}"),
                }
            }
            bail!("verifikasi password 2FA gagal")
        }
        Err(SignInError::InvalidCode) => bail!("kode OTP tidak valid"),
        Err(SignInError::InvalidPassword(_)) => bail!("password 2FA salah"),
        Err(SignInError::SignUpRequired) => {
            bail!("nomor belum terdaftar di Telegram; daftar lewat aplikasi resmi terlebih dahulu")
        }
        Err(SignInError::Other(e)) => bail!("login gagal: {e}"),
    }
}

async fn prompt_via_channel(
    label: &str,
    console_rx: &mut mpsc::UnboundedReceiver<String>,
    shutdown: &mut watch::Receiver<bool>,
) -> Result<Option<String>> {
    loop {
        print!("{label}");
        let _ = io::stdout().flush();

        tokio::select! {
            _ = shutdown.changed() => {
                if *shutdown.borrow() {
                    return Ok(None);
                }
            }
            maybe_line = console_rx.recv() => {
                match maybe_line {
                    None => bail!("input terminal ditutup (EOF)"),
                    Some(line) => {
                        let trimmed = line.trim();
                        if trimmed.is_empty() {
                            println!("Input tidak boleh kosong.");
                            continue;
                        }
                        if trimmed.eq_ignore_ascii_case("batal")
                            || trimmed.eq_ignore_ascii_case("cancel")
                        {
                            println!("Login dibatalkan.");
                            return Ok(None);
                        }
                        return Ok(Some(trimmed.to_string()));
                    }
                }
            }
        }
    }
}

pub fn base64url_nopad(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    let mut i = 0;
    while i < input.len() {
        let b0 = input[i];
        let b1 = if i + 1 < input.len() { input[i + 1] } else { 0 };
        let b2 = if i + 2 < input.len() { input[i + 2] } else { 0 };

        out.push(TABLE[(b0 >> 2) as usize] as char);
        out.push(TABLE[(((b0 & 0x03) << 4) | (b1 >> 4)) as usize] as char);
        if i + 1 < input.len() {
            out.push(TABLE[(((b1 & 0x0f) << 2) | (b2 >> 6)) as usize] as char);
        }
        if i + 2 < input.len() {
            out.push(TABLE[(b2 & 0x3f) as usize] as char);
        }
        i += 3;
    }
    out
}

pub fn render_qr_terminal(url: &str) -> Result<String> {
    let code = QrCode::new(url.as_bytes()).context("gagal menyusun matriks QR")?;
    // Konsol Pterodactyl berlatar gelap: modul terang diisi blok penuh agar quiet zone terlihat jelas.
    let rendered = code
        .render::<Dense1x2>()
        .dark_color(Dense1x2::Light)
        .light_color(Dense1x2::Dark)
        .quiet_zone(true)
        .build();
    Ok(rendered)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64url_matches_rfc4648_vectors() {
        assert_eq!(base64url_nopad(b""), "");
        assert_eq!(base64url_nopad(b"f"), "Zg");
        assert_eq!(base64url_nopad(b"fo"), "Zm8");
        assert_eq!(base64url_nopad(b"foo"), "Zm9v");
        assert_eq!(base64url_nopad(b"foobar"), "Zm9vYmFy");
        assert_eq!(base64url_nopad(&[0xfb, 0xff, 0xbf]), "-_-_");
    }

    #[test]
    fn qr_renders_compact_unicode_matrix() {
        let qr = render_qr_terminal("tg://login?token=AQIDBAUGBwg").unwrap();
        let lines: Vec<&str> = qr.lines().collect();
        assert!(lines.len() >= 10 && lines.len() <= 25);
        assert!(qr.contains('\u{2588}'));
    }

    #[test]
    fn parses_console_login_commands() {
        assert_eq!(
            parse_console_command("login akun2"),
            ConsoleCmd::Login {
                account: "akun2".into(),
                force_otp: false,
            }
        );
        assert_eq!(
            parse_console_command("login otp akun2"),
            ConsoleCmd::Login {
                account: "akun2".into(),
                force_otp: true,
            }
        );
        assert_eq!(
            parse_console_command("login --otp akun2"),
            ConsoleCmd::Login {
                account: "akun2".into(),
                force_otp: true,
            }
        );
        assert_eq!(
            parse_console_command("login akun2 otp"),
            ConsoleCmd::Login {
                account: "akun2".into(),
                force_otp: true,
            }
        );
        assert_eq!(parse_console_command("help"), ConsoleCmd::Help);
        assert_eq!(parse_console_command("   "), ConsoleCmd::Empty);
        assert!(matches!(
            parse_console_command("foo bar"),
            ConsoleCmd::Unknown(_)
        ));
    }
}
