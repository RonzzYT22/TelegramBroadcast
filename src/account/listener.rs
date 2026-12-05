use crate::account::Ctx;
use crate::commands::{self, parser};
use anyhow::{anyhow, Result};
use grammers_client::update::Update;
use grammers_client::Client;
use grammers_mtsender::UpdatesConfiguration;
use grammers_session::types::PeerKind;
use grammers_session::updates::UpdatesLike;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{mpsc, watch};

pub async fn listen(
    client: Client,
    updates: mpsc::Receiver<UpdatesLike>,
    ctx: Arc<Ctx>,
    mut shutdown: watch::Receiver<bool>,
) -> Result<()> {
    let me = client.get_me().await?;
    let my_id = me.id();
    tracing::info!(account = %ctx.name, my_id = %my_id, "listener aktif di Saved Messages");

    let mut stream = client
        .stream_updates(updates, UpdatesConfiguration { catch_up: false })
        .await
        .map_err(|e| anyhow!("gagal membuka stream update: {e}"))?;

    loop {
        if *shutdown.borrow() {
            break;
        }

        tokio::select! {
            _ = shutdown.changed() => {
                if *shutdown.borrow() {
                    break;
                }
            }
            res = stream.next() => {
                let update = match res {
                    Ok(u) => u,
                    Err(e) => {
                        tracing::error!(account = %ctx.name, error = %e, "gagal menerima update");
                        tokio::select! {
                            _ = tokio::time::sleep(Duration::from_secs(3)) => continue,
                            _ = shutdown.changed() => break,
                        }
                    }
                };

                if let Update::NewMessage(msg) = update {
                    let peer_id = msg.peer_id();
                    let is_saved = peer_id == my_id;
                    // Di grup/channel, hanya proses pesan keluar dari akun sendiri.
                    // Di Saved Messages, Telegram dapat mengirim UpdateShortMessage dengan outgoing=false.
                    let is_group_outgoing = msg.outgoing()
                        && matches!(peer_id.kind(), PeerKind::Chat | PeerKind::Channel);
                    if !is_saved && !is_group_outgoing {
                        continue;
                    }

                    if let Some((cmd, body_offset)) = parser::parse_with_body_offset(msg.text()) {
                        if !is_saved && cmd == parser::Cmd::Unknown {
                            continue;
                        }
                        let ctx = Arc::clone(&ctx);
                        let inner = msg.into_inner();
                        tracing::info!(account = %ctx.name, ?cmd, "memproses command");
                        tokio::spawn(async move {
                            if let Err(e) = commands::handle(ctx, inner, cmd, body_offset).await {
                                tracing::error!(error = %e, "gagal memproses command");
                            }
                        });
                    }
                }
            }
        }
    }

    if let Err(e) = stream.sync_update_state().await {
        tracing::warn!(account = %ctx.name, error = %e, "gagal sinkron update state saat shutdown");
    }
    Ok(())
}
