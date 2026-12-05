pub mod handlers;
pub mod parser;

use crate::account::Ctx;
use anyhow::Result;
use grammers_client::message::Message;
use parser::Cmd;
use std::sync::Arc;

pub async fn handle(
    ctx: Arc<Ctx>,
    msg: Message,
    cmd: Cmd,
    body_offset: Option<usize>,
) -> Result<()> {
    let from_group = msg.peer_id() != ctx.self_ref.id;
    match cmd {
        Cmd::Help => handlers::help(&ctx).await?,
        Cmd::Status => handlers::status(&ctx).await?,
        Cmd::Pause => handlers::pause(&ctx).await?,
        Cmd::Resume => handlers::resume(&ctx).await?,
        Cmd::Cancel { all } => handlers::cancel(&ctx, all).await?,
        Cmd::Schedule {
            minutes,
            text,
            mode,
        } => handlers::schedule(&ctx, &msg, minutes, text, body_offset, mode).await?,
        Cmd::Jobs => handlers::jobs(&ctx).await?,
        Cmd::DelJob(id) => handlers::del_job(&ctx, id).await?,
        Cmd::Broadcast { text, mode, dry } => {
            handlers::broadcast(&ctx, &msg, text, body_offset, mode, dry).await?;
        }
        Cmd::SetDelay(min, max) => handlers::set_delay(&ctx, min, max).await?,
        Cmd::SetStyle(style) => handlers::set_style(&ctx, style).await?,
        Cmd::SetMode(mode) => handlers::set_mode(&ctx, mode).await?,
        Cmd::History(n) => handlers::history(&ctx, n).await?,
        Cmd::Sync => handlers::sync(&ctx).await?,
        Cmd::Groups(page) => handlers::list_groups(&ctx, page).await?,
        Cmd::Bl {
            target,
            reason,
            raw_args,
        } => {
            handlers::bl(
                &ctx,
                &msg,
                target.as_deref(),
                reason.as_deref(),
                raw_args.as_deref(),
            )
            .await?;
        }
        Cmd::Unbl(target) => handlers::unbl(&ctx, &msg, target.as_deref()).await?,
        Cmd::ListBl(page) => handlers::list_bl(&ctx, page).await?,
        Cmd::BlReason { id, reason } => handlers::bl_reason(&ctx, &msg, id, &reason).await?,
        Cmd::ClearBlAuto => handlers::clear_bl_auto(&ctx).await?,
        Cmd::Unknown => handlers::unknown(&ctx).await?,
    }
    // Hapus pesan command keluar di grup agar tidak terlihat anggota lain; hasil tetap dikirim ke Saved Messages.
    if from_group {
        let _ = msg.delete().await;
    }
    Ok(())
}
