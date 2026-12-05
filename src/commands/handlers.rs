use crate::account::Ctx;
use crate::broadcast::engine::{daily_sent_for_date, Engine};
use crate::broadcast::payload::{
    encode_entities, has_direct_media, resolve_album_messages, resolve_reply_source,
    slice_entities, Payload,
};
use crate::broadcast::report;
use crate::commands::parser::looks_like_explicit_target;
use crate::groups::{
    self, add_blacklist_entry, clear_auto_blacklist, encode_peer_ref, paginate,
    remove_blacklist_entry, resolve_group, update_blacklist_reason, PAGE_SIZE,
};
use crate::models::{
    to_wib, BlSource, Content, GroupEntry, Job, JobKind, JobState, SendMode, UiStyle,
};
use crate::scheduler::cancel_all_interval_jobs;
use crate::ui::theme::{ICON_ABORT, ICON_PAUSE, ICON_RUN, ICON_WARN};
use crate::ui::views::{self, StatusView};
use anyhow::Result;
use chrono::{Duration, Utc};
use grammers_client::message::Message;
use grammers_client::peer::Peer;
use std::collections::HashSet;
use std::sync::atomic::Ordering;
use std::sync::Arc;

async fn respond(ctx: &Ctx, text: &str) -> Result<()> {
    let style = ctx.settings.read(|s| s.ui_style).await;
    report::send_formatted(&ctx.client, ctx.self_ref, style, text).await?;
    Ok(())
}

pub async fn help(ctx: &Arc<Ctx>) -> Result<()> {
    let style = ctx.settings.read(|s| s.ui_style).await;
    respond(ctx, &views::help(style)).await
}

pub async fn status(ctx: &Arc<Ctx>) -> Result<()> {
    let st = ctx.settings.read(|s| s.clone()).await;
    let state = ctx.control.state();
    let progress = ctx.control.progress();
    let (active_groups, total_groups) = ctx
        .groups
        .read(|g| {
            let active = g
                .groups
                .iter()
                .filter(|x| x.active && x.kind != "channel")
                .count();
            (active, g.groups.len())
        })
        .await;
    let bl_count = ctx.blacklist.read(|b| b.entries.len()).await;
    let scheduled_jobs = ctx
        .jobs
        .read(|j| {
            j.jobs
                .iter()
                .filter(|x| x.state == JobState::Scheduled)
                .count()
        })
        .await;
    let today = to_wib(Utc::now()).date_naive();
    let sent_today = ctx.history.read(|h| daily_sent_for_date(h, today)).await;

    let text = views::status(
        st.ui_style,
        &StatusView {
            account: &ctx.name,
            state,
            progress: progress.as_ref(),
            active_groups,
            total_groups,
            blacklist_count: bl_count,
            scheduled_jobs,
            settings: &st,
            sent_today,
        },
    );
    respond(ctx, &text).await
}

pub async fn pause(ctx: &Arc<Ctx>) -> Result<()> {
    let style = ctx.settings.read(|s| s.ui_style).await;
    let text = if ctx.control.pause() {
        views::action_info(
            style,
            &format!("{ICON_PAUSE} Bot Dijeda"),
            "Broadcast dan scheduler dijeda. Kirim /resume untuk lanjut.",
        )
    } else {
        views::action_warn(style, "Sudah Dijeda", "Bot sudah dalam keadaan pause.")
    };
    respond(ctx, &text).await
}

pub async fn resume(ctx: &Arc<Ctx>) -> Result<()> {
    let style = ctx.settings.read(|s| s.ui_style).await;
    let run_active = ctx.active_run.load(Ordering::SeqCst);
    let text = if ctx.control.resume(run_active) {
        views::action_ok(
            style,
            &format!("{ICON_RUN} Dilanjutkan"),
            "Broadcast dan scheduler aktif kembali.",
        )
    } else {
        views::action_warn(
            style,
            "Tidak Dijeda",
            "Bot tidak sedang dalam keadaan pause.",
        )
    };
    respond(ctx, &text).await
}

pub async fn cancel(ctx: &Arc<Ctx>, all: bool) -> Result<()> {
    let style = ctx.settings.read(|s| s.ui_style).await;
    let run_active = ctx.active_run.load(Ordering::SeqCst);
    let cancelled_run = ctx.control.cancel(run_active);

    let text = if all {
        let removed_jobs = ctx.jobs.update(cancel_all_interval_jobs).await?;
        views::action_info(
            style,
            &format!("{ICON_ABORT} Pembatalan Total"),
            &format!(
                "Run aktif: {} | Job interval dihapus: {removed_jobs}",
                if cancelled_run {
                    "dibatalkan"
                } else {
                    "tidak ada"
                }
            ),
        )
    } else if cancelled_run {
        views::action_info(
            style,
            &format!("{ICON_ABORT} Pembatalan Diminta"),
            "Run broadcast aktif akan berhenti pada iterasi berikutnya.",
        )
    } else {
        views::action_warn(
            style,
            "Tidak Ada Run Aktif",
            "Tidak ada broadcast yang sedang berjalan.",
        )
    };
    respond(ctx, &text).await
}

pub async fn schedule(
    ctx: &Arc<Ctx>,
    msg: &Message,
    minutes: u64,
    text: Option<String>,
    body_offset: Option<usize>,
    mode: Option<SendMode>,
) -> Result<()> {
    let style = ctx.settings.read(|s| s.ui_style).await;
    let content = if has_direct_media(msg) {
        if mode == Some(SendMode::Forward) {
            let reply = views::action_warn(
                style,
                "Mode Forward Butuh Reply",
                "Gunakan /schedule <durasi> [caption] untuk media langsung.",
            );
            return respond(ctx, &reply).await;
        }
        let (cap, cap_ents) = match (text, body_offset) {
            (Some(t), Some(off)) => {
                let ents = slice_entities(msg.text(), off, &t, msg.fmt_entities());
                (t, encode_entities(&ents))
            }
            (Some(t), None) => (t, Vec::new()),
            (None, _) => (String::new(), Vec::new()),
        };
        Content::ReplyRef {
            peer_packed: encode_peer_ref(ctx.self_ref)?,
            message_id: msg.id(),
            caption_override: Some(cap),
            caption_entities_tl: cap_ents,
        }
    } else if let Some(t) = text {
        let ents = body_offset
            .map(|off| slice_entities(msg.text(), off, &t, msg.fmt_entities()))
            .unwrap_or_default();
        Content::Text {
            text: t,
            entities_tl: encode_entities(&ents),
        }
    } else {
        let groups = ctx.groups.read(|g| g.groups.clone()).await;
        match resolve_reply_source(&ctx.client, msg, &groups, ctx.self_ref).await? {
            Some((source_msg, from)) => Content::ReplyRef {
                peer_packed: encode_peer_ref(from)?,
                message_id: source_msg.id(),
                caption_override: None,
                caption_entities_tl: Vec::new(),
            },
            None => {
                let reply = views::action_warn(
                    style,
                    "Konten Belum Ada",
                    "Sertakan teks, lampirkan media, atau reply ke pesan sumber.",
                );
                return respond(ctx, &reply).await;
            }
        }
    };

    let send_mode = match mode {
        Some(m) => m,
        None => ctx.settings.read(|s| s.default_mode).await,
    };

    let now = Utc::now();
    let next_interval = now + Duration::minutes(minutes as i64);
    let job_id = ctx
        .jobs
        .update(|j| {
            let id = j.next_id.max(1);
            j.next_id = id + 1;
            j.jobs.push(Job {
                id,
                kind: JobKind::Interval { minutes },
                content,
                mode: send_mode,
                state: JobState::Scheduled,
                created_at: now,
                last_run_at: None,
                // Jalankan broadcast pertama langsung saat schedule dibuat.
                next_run_at: Some(now),
            });
            id
        })
        .await?;

    let mut reply = views::action_ok(
        style,
        &format!("Job #{job_id} Dijadwalkan (tiap {minutes}m)"),
        &format!(
            "Broadcast pertama langsung dijalankan. Berikutnya: {}",
            to_wib(next_interval).format("%Y-%m-%d %H:%M WIB")
        ),
    );
    if minutes < 30 {
        reply.push_str("\n\n");
        reply.push_str(&views::alert(
            style,
            ICON_WARN,
            "Interval Terlalu Rapat",
            &format!("Interval {minutes}m < 30 menit meningkatkan risiko PEER_FLOOD"),
            "Pertimbangkan interval >= 30m agar akun tetap aman.",
        ));
    }
    respond(ctx, &reply).await?;
    ctx.schedule_wake.notify_one();
    Ok(())
}

pub async fn jobs(ctx: &Arc<Ctx>) -> Result<()> {
    let style = ctx.settings.read(|s| s.ui_style).await;
    let list = ctx.jobs.read(|j| j.jobs.clone()).await;
    respond(ctx, &views::jobs(style, &list)).await
}

pub async fn del_job(ctx: &Arc<Ctx>, id: u32) -> Result<()> {
    let style = ctx.settings.read(|s| s.ui_style).await;
    let removed = ctx
        .jobs
        .update(|j| {
            let before = j.jobs.len();
            j.jobs.retain(|x| x.id != id);
            j.jobs.len() < before
        })
        .await?;

    let reply = if removed {
        views::action_ok(style, &format!("Job #{id} Dihapus"), "Jadwal dihentikan.")
    } else {
        views::action_warn(
            style,
            &format!("Job #{id} Tidak Ditemukan"),
            "Periksa daftar lewat /jobs.",
        )
    };
    respond(ctx, &reply).await
}

pub async fn broadcast(
    ctx: &Arc<Ctx>,
    msg: &Message,
    text: Option<String>,
    body_offset: Option<usize>,
    mode: Option<SendMode>,
    dry: bool,
) -> Result<()> {
    let style = ctx.settings.read(|s| s.ui_style).await;
    let payload = if has_direct_media(msg) {
        if mode == Some(SendMode::Forward) {
            let reply = views::action_warn(
                style,
                "Mode Forward Butuh Reply",
                "Gunakan /broadcast [teks] untuk kirim media langsung.",
            );
            return respond(ctx, &reply).await;
        }
        let cap = match (text, body_offset) {
            (Some(t), Some(off)) => {
                let ents = slice_entities(msg.text(), off, &t, msg.fmt_entities());
                (t, ents)
            }
            (Some(t), None) => (t, Vec::new()),
            (None, _) => (String::new(), Vec::new()),
        };
        Payload::Source {
            msg: Box::new(msg.clone()),
            from: ctx.self_ref,
            caption_override: Some(cap),
        }
    } else if let Some(t) = text {
        let entities = body_offset
            .map(|off| slice_entities(msg.text(), off, &t, msg.fmt_entities()))
            .unwrap_or_default();
        Payload::Text { text: t, entities }
    } else {
        let groups = ctx.groups.read(|g| g.groups.clone()).await;
        match resolve_reply_source(&ctx.client, msg, &groups, ctx.self_ref).await? {
            Some((source_msg, from)) => {
                let mut album = resolve_album_messages(&ctx.client, from, source_msg).await?;
                if album.len() >= 2 {
                    Payload::Album { msgs: album, from }
                } else if let Some(single) = album.pop() {
                    Payload::Source {
                        msg: Box::new(single),
                        from,
                        caption_override: None,
                    }
                } else {
                    return Ok(());
                }
            }
            None => {
                let reply = views::action_warn(
                    style,
                    "Konten Belum Ada",
                    "Sertakan teks, lampirkan media dengan caption /broadcast, atau reply pesan.",
                );
                return respond(ctx, &reply).await;
            }
        }
    };

    if Engine::try_acquire_run(&ctx.active_run).is_err() {
        let reply = views::action_warn(
            style,
            "Broadcast Sedang Berjalan",
            "Tunggu hingga selesai atau kirim /cancel.",
        );
        return respond(ctx, &reply).await;
    }

    let send_mode = match mode {
        Some(m) => m,
        None => ctx.settings.read(|s| s.default_mode).await,
    };

    let engine = ctx.engine();
    let account_name = ctx.name.clone();
    tokio::spawn(async move {
        if let Err(e) = engine.run_acquired(None, payload, send_mode, dry).await {
            tracing::error!(account = %account_name, error = %e, "broadcast gagal");
            let cur_style = engine.settings.read(|s| s.ui_style).await;
            let _ = engine
                .notify
                .send(crate::broadcast::report::NotifyMsg::Post(views::alert(
                    cur_style,
                    crate::ui::theme::ICON_ERR,
                    "Broadcast Gagal",
                    &e.to_string(),
                    "Periksa log server atau jalankan /status.",
                )));
        }
    });

    Ok(())
}

pub async fn set_delay(ctx: &Arc<Ctx>, min: u64, max: u64) -> Result<()> {
    let style = ctx.settings.read(|s| s.ui_style).await;
    ctx.settings
        .update(|s| {
            s.delay_min_secs = min;
            s.delay_max_secs = max;
        })
        .await?;
    let reply = views::action_ok(
        style,
        "Jeda Diperbarui",
        &format!("Jeda antar grup diset ke {min}-{max} detik."),
    );
    respond(ctx, &reply).await
}

pub async fn set_style(ctx: &Arc<Ctx>, new_style: UiStyle) -> Result<()> {
    ctx.settings
        .update(|s| {
            s.ui_style = new_style;
        })
        .await?;
    let label = match new_style {
        UiStyle::Rich => "rich",
        UiStyle::Plain => "plain",
    };
    let reply = views::action_ok(
        new_style,
        "Gaya Tampilan Diperbarui",
        &format!("Mode tampilan sekarang: {label}."),
    );
    respond(ctx, &reply).await
}

pub async fn set_mode(ctx: &Arc<Ctx>, new_mode: SendMode) -> Result<()> {
    let style = ctx.settings.read(|s| s.ui_style).await;
    ctx.settings
        .update(|s| {
            s.default_mode = new_mode;
        })
        .await?;
    let label = match new_mode {
        SendMode::Copy => "copy (tanpa label forward)",
        SendMode::Forward => "forward (dengan label Forwarded from)",
    };
    let reply = views::action_ok(
        style,
        "Mode Default Diperbarui",
        &format!("Mode kirim bawaan sekarang: {label}."),
    );
    respond(ctx, &reply).await
}

pub async fn history(ctx: &Arc<Ctx>, n: usize) -> Result<()> {
    let style = ctx.settings.read(|s| s.ui_style).await;
    let runs = ctx.history.read(|h| h.runs.clone()).await;
    respond(ctx, &views::history(style, &runs, n)).await
}

pub async fn sync(ctx: &Arc<Ctx>) -> Result<()> {
    let style = ctx.settings.read(|s| s.ui_style).await;
    respond(
        ctx,
        &views::action_info(style, "Sinkronisasi Grup", "Mengambil daftar dialog..."),
    )
    .await?;
    let (total, targets) = groups::sync_groups(&ctx.client, &ctx.groups).await?;
    let channels = total.saturating_sub(targets);
    let reply = views::action_ok(
        style,
        "Sinkronisasi Selesai",
        &format!("Total: {total} | Target grup: {targets} | Channel dilewati: {channels}"),
    );
    respond(ctx, &reply).await
}

pub async fn list_groups(ctx: &Arc<Ctx>, page: usize) -> Result<()> {
    let style = ctx.settings.read(|s| s.ui_style).await;
    let bl_ids: HashSet<i64> = ctx
        .blacklist
        .read(|b| b.entries.iter().map(|e| e.group_id).collect())
        .await;
    let groups = ctx.groups.read(|g| g.groups.clone()).await;
    let (cur_page, total_pages, slice) = paginate(&groups, page, PAGE_SIZE);
    let text = views::groups(style, slice, &bl_ids, cur_page, total_pages, groups.len());
    respond(ctx, &text).await
}

fn current_group_info(msg: &Message, groups: &[GroupEntry]) -> Option<(i64, String)> {
    let id = msg.peer_id().bot_api_dialog_id()?;
    let title = match msg.peer() {
        Some(Peer::Group(g)) => g.title().map(String::from),
        Some(Peer::Channel(c)) => Some(c.title().to_string()),
        _ => None,
    }
    .or_else(|| groups.iter().find(|g| g.id == id).map(|g| g.title.clone()))
    .unwrap_or_else(|| format!("Grup {id}"));
    Some((id, title))
}

pub async fn bl(
    ctx: &Arc<Ctx>,
    msg: &Message,
    target: Option<&str>,
    reason: Option<&str>,
    raw_args: Option<&str>,
) -> Result<()> {
    let style = ctx.settings.read(|s| s.ui_style).await;
    let groups = ctx.groups.read(|g| g.groups.clone()).await;
    let in_group = msg.peer_id() != ctx.self_ref.id;

    let (group_id, group_title, reason_text) =
        if in_group && !target.is_some_and(looks_like_explicit_target) {
            let Some((id, title)) = current_group_info(msg, &groups) else {
                let reply = views::action_warn(
                    style,
                    "Grup Tidak Dikenali",
                    "Gagal membaca ID grup ini. Gunakan /bl <id|@username> di Saved Messages.",
                );
                return respond(ctx, &reply).await;
            };
            let r = raw_args
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("manual")
                .to_string();
            (id, title, r)
        } else {
            let Some(t) = target else {
                let reply = views::action_warn(
                    style,
                    "Target Belum Ada",
                    "Gunakan /bl <id|@username|link> [alasan], atau ketik /bl langsung di grup.",
                );
                return respond(ctx, &reply).await;
            };
            let found = match resolve_group(&groups, t) {
                Ok(Some(g)) => g.clone(),
                Ok(None) => {
                    let reply = views::action_warn(
                        style,
                        "Target Tidak Ditemukan",
                        "Jalankan /sync atau periksa ID/@username.",
                    );
                    return respond(ctx, &reply).await;
                }
                Err(e) => {
                    let reply = views::action_warn(style, "Target Tidak Valid", &e.to_string());
                    return respond(ctx, &reply).await;
                }
            };
            (
                found.id,
                found.title,
                reason.unwrap_or("manual").to_string(),
            )
        };

    let added = ctx
        .blacklist
        .update(|b| {
            add_blacklist_entry(
                b,
                group_id,
                group_title.clone(),
                reason_text.clone(),
                BlSource::Manual,
                Utc::now(),
            )
        })
        .await?;

    let reply = if added {
        views::action_ok(
            style,
            &format!("Blacklist: {group_title}"),
            &format!("ID: {group_id} | Alasan: {reason_text}"),
        )
    } else {
        views::action_info(
            style,
            "Sudah di Blacklist",
            &format!("{group_title} ({group_id}) sudah terdaftar."),
        )
    };
    respond(ctx, &reply).await
}

pub async fn unbl(ctx: &Arc<Ctx>, msg: &Message, target: Option<&str>) -> Result<()> {
    let style = ctx.settings.read(|s| s.ui_style).await;
    let groups = ctx.groups.read(|g| g.groups.clone()).await;
    let in_group = msg.peer_id() != ctx.self_ref.id;

    let target_id = match target {
        None if in_group => match msg.peer_id().bot_api_dialog_id() {
            Some(id) => id,
            None => {
                let reply = views::action_warn(
                    style,
                    "Grup Tidak Dikenali",
                    "Gagal membaca ID grup ini. Gunakan /unbl <id|@username> di Saved Messages.",
                );
                return respond(ctx, &reply).await;
            }
        },
        None => {
            let reply = views::action_warn(
                style,
                "Target Belum Ada",
                "Gunakan /unbl <id|@username|link>, atau ketik /unbl langsung di grup.",
            );
            return respond(ctx, &reply).await;
        }
        Some(t) => match resolve_group(&groups, t) {
            Ok(Some(g)) => g.id,
            Ok(None) => {
                if let Ok(id) = t.trim().parse::<i64>() {
                    id
                } else {
                    let reply = views::action_warn(
                        style,
                        "Target Tidak Ditemukan",
                        "Gunakan ID grup atau @username yang ada di /sync.",
                    );
                    return respond(ctx, &reply).await;
                }
            }
            Err(e) => {
                let reply = views::action_warn(style, "Target Tidak Valid", &e.to_string());
                return respond(ctx, &reply).await;
            }
        },
    };

    let removed = ctx
        .blacklist
        .update(|b| remove_blacklist_entry(b, target_id))
        .await?;

    let reply = match removed {
        Some(e) => views::action_ok(
            style,
            "Dihapus dari Blacklist",
            &format!("{} ({})", e.title, e.group_id),
        ),
        None => views::action_warn(
            style,
            "Tidak Ada di Blacklist",
            &format!("Grup {target_id} tidak terdaftar."),
        ),
    };
    respond(ctx, &reply).await
}

pub async fn list_bl(ctx: &Arc<Ctx>, page: usize) -> Result<()> {
    let style = ctx.settings.read(|s| s.ui_style).await;
    let entries = ctx.blacklist.read(|b| b.entries.clone()).await;
    let (cur_page, total_pages, slice) = paginate(&entries, page, PAGE_SIZE);
    let text = views::blacklist(style, slice, cur_page, total_pages, entries.len());
    respond(ctx, &text).await
}

pub async fn bl_reason(ctx: &Arc<Ctx>, msg: &Message, id: Option<i64>, reason: &str) -> Result<()> {
    let style = ctx.settings.read(|s| s.ui_style).await;
    let in_group = msg.peer_id() != ctx.self_ref.id;
    let target_id = match id {
        Some(v) => v,
        None if in_group => match msg.peer_id().bot_api_dialog_id() {
            Some(v) => v,
            None => {
                let reply = views::action_warn(
                    style,
                    "Grup Tidak Dikenali",
                    "Gagal membaca ID grup ini. Gunakan /blreason <id> <alasan>.",
                );
                return respond(ctx, &reply).await;
            }
        },
        None => {
            let reply = views::action_warn(
                style,
                "ID Grup Belum Ada",
                "Gunakan /blreason <id> <alasan>, atau ketik /blreason <alasan> langsung di grup.",
            );
            return respond(ctx, &reply).await;
        }
    };

    let updated = ctx
        .blacklist
        .update(|b| update_blacklist_reason(b, target_id, reason.to_string()))
        .await?;

    let reply = if updated {
        views::action_ok(
            style,
            "Alasan Diperbarui",
            &format!("ID: {target_id} | Alasan: {reason}"),
        )
    } else {
        views::action_warn(
            style,
            "Tidak Ada di Blacklist",
            &format!("Grup {target_id} tidak ditemukan."),
        )
    };
    respond(ctx, &reply).await
}

pub async fn clear_bl_auto(ctx: &Arc<Ctx>) -> Result<()> {
    let style = ctx.settings.read(|s| s.ui_style).await;
    let removed = ctx.blacklist.update(clear_auto_blacklist).await?;
    let reply = views::action_ok(
        style,
        "Blacklist Otomatis Dibersihkan",
        &format!("Entri dihapus: {removed}"),
    );
    respond(ctx, &reply).await
}

pub async fn unknown(ctx: &Arc<Ctx>) -> Result<()> {
    let style = ctx.settings.read(|s| s.ui_style).await;
    let reply = views::action_warn(
        style,
        "Command Tidak Dikenali",
        "Ketik /help untuk melihat daftar perintah.",
    );
    respond(ctx, &reply).await
}
