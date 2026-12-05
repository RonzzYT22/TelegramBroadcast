use crate::broadcast::control::{ActiveProgress, RunState};
use crate::models::{
    to_wib, BlSource, BlacklistEntry, GroupEntry, Job, JobKind, JobState, Run, SendMode, Settings,
    Totals, UiStyle,
};
use crate::ui::format::{
    escape_html, pad_left, pad_right, percent, progress_bar, render_style, sanitize_table_text,
    truncate_chars,
};
use crate::ui::theme::*;
use std::collections::{BTreeMap, HashSet};

pub struct StatusView<'a> {
    pub account: &'a str,
    pub state: RunState,
    pub progress: Option<&'a ActiveProgress>,
    pub active_groups: usize,
    pub total_groups: usize,
    pub blacklist_count: usize,
    pub scheduled_jobs: usize,
    pub settings: &'a Settings,
    pub sent_today: u32,
}

pub struct RunSummaryView<'a> {
    pub run: &'a Run,
    pub mode: SendMode,
    pub fallback_count: usize,
    pub group_titles: &'a BTreeMap<i64, String>,
    pub auto_blacklisted: &'a [(String, String)],
}

fn state_icon(state: RunState) -> &'static str {
    match state {
        RunState::Idle => ICON_INFO,
        RunState::Running => ICON_RUN,
        RunState::Paused => ICON_PAUSE,
        RunState::Cancelled => ICON_ABORT,
    }
}

fn mode_label(mode: SendMode) -> &'static str {
    match mode {
        SendMode::Copy => "copy",
        SendMode::Forward => "forward",
    }
}

pub fn help(style: UiStyle) -> String {
    let html = format!(
        "<b>{ICON_INFO} Panduan Perintah</b>\n\
        <blockquote expandable><b>Broadcast &amp; Jadwal</b>\n\
        <pre>/broadcast &lt;teks&gt;   kirim teks\n\
/broadcast          reply/caption\n\
/broadcast forward  reply forward\n\
/broadcast dry      simulasi\n\
/schedule &lt;dur&gt;     jadwal rutin\n\
/jobs               daftar job\n\
/deljob &lt;id&gt;        hapus job</pre></blockquote>\n\
        <blockquote expandable><b>Kontrol Global</b>\n\
        <pre>/pause              jeda semua\n\
/resume             lanjutkan\n\
/cancel             batal run\n\
/cancel all         batal + jobs\n\
/status             status akun</pre></blockquote>\n\
        <blockquote expandable><b>Blacklist</b> (bisa langsung di grup)\n\
        <pre>/bl [target] [als]  tambah BL\n\
/unbl [target]      hapus BL\n\
/listbl [hal]       daftar BL\n\
/blreason [id] &lt;a&gt;  ubah alasan\n\
/clearbl auto       hapus auto</pre></blockquote>\n\
        <blockquote expandable><b>Grup &amp; Pengaturan</b>\n\
        <pre>/sync               sinkron grup\n\
/groups [hal]       daftar grup\n\
/history [n]        riwayat run\n\
/set delay min max  jeda (detik)\n\
/set mode copy|fwd  mode kirim\n\
/set style rich|pl  gaya pesan</pre></blockquote>"
    );
    render_style(style, html)
}

pub fn status(style: UiStyle, v: &StatusView<'_>) -> String {
    let icon = state_icon(v.state);
    let acc = escape_html(v.account);

    let mut body = format!("<b>{icon} Status {acc}</b>\n");

    let mut quote = format!("State: <b>{}</b>", v.state);
    if let Some(p) = v.progress {
        let job_lbl = p
            .job_id
            .map(|id| format!("job #{id}"))
            .unwrap_or_else(|| "manual".to_string());
        quote.push_str(&format!(
            "\nRun: <code>{}</code> ({job_lbl})",
            escape_html(&p.run_id)
        ));
    }
    body.push_str(&format!("<blockquote>{quote}</blockquote>\n"));

    if let Some(p) = v.progress {
        let pct = percent(p.done, p.total);
        let bar = progress_bar(p.done, p.total);
        let eta = format!("~{}s", p.eta_secs());
        let prog_val = format!("{}/{} ({pct}%)", p.done, p.total);
        body.push_str(&format!(
            "<pre>{}\n{bar}\n{}\n{}\n{}\n{}</pre>\n",
            format_kv("Progress", &prog_val),
            format_kv("Terkirim", &p.totals.sent.to_string()),
            format_kv("Gagal", &p.totals.failed.to_string()),
            format_kv("Dilewati", &p.totals.skipped.to_string()),
            format_kv("ETA", &eta),
        ));
    }

    let grp_val = format!("{}/{}", v.active_groups, v.total_groups);
    let delay_val = format!(
        "{}-{}s",
        v.settings.delay_min_secs, v.settings.delay_max_secs
    );
    let daily_val = format!("{}/{}", v.sent_today, v.settings.daily_send_limit);
    body.push_str(&format!(
        "<pre>{}\n{}\n{}\n{}\n{}</pre>",
        format_kv("Grup", &grp_val),
        format_kv("Blacklist", &v.blacklist_count.to_string()),
        format_kv("Jobs", &v.scheduled_jobs.to_string()),
        format_kv("Delay", &delay_val),
        format_kv("Harian", &daily_val),
    ));

    render_style(style, body)
}

pub fn progress(
    style: UiStyle,
    run_id: &str,
    done: usize,
    total: usize,
    totals: &Totals,
    eta_secs: u64,
    dry_run: bool,
) -> String {
    let pct = percent(done, total);
    let bar = progress_bar(done, total);
    let dry_tag = if dry_run { " [DRY]" } else { "" };
    let prog_val = format!("{done}/{total} ({pct}%)");
    let html = format!(
        "<b>{ICON_RUN} Broadcast Berjalan{dry_tag}</b>\n\
        <blockquote>Run: <code>{}</code></blockquote>\n\
        <pre>{}\n{bar}\n{}\n{}\n{}\n{}</pre>",
        escape_html(run_id),
        format_kv("Progress", &prog_val),
        format_kv("Terkirim", &totals.sent.to_string()),
        format_kv("Gagal", &totals.failed.to_string()),
        format_kv("Dilewati", &totals.skipped.to_string()),
        format_kv("ETA", &format!("~{eta_secs}s")),
    );
    render_style(style, html)
}

pub fn run_summary(style: UiStyle, v: &RunSummaryView<'_>) -> String {
    let (icon, title) = match v.run.status.as_str() {
        "completed" => (ICON_OK, "Broadcast Selesai"),
        "cancelled" => (ICON_ABORT, "Broadcast Dibatalkan"),
        _ => (ICON_ERR, "Broadcast Dihentikan"),
    };
    let dur_secs = v
        .run
        .finished_at
        .map(|f| (f - v.run.started_at).num_seconds().max(0))
        .unwrap_or(0);

    let mut quote = format!(
        "Run: <code>{}</code>\nMode: {} | Durasi: {}s",
        escape_html(&v.run.run_id),
        mode_label(v.mode),
        dur_secs
    );
    if v.fallback_count > 0 {
        quote.push_str(&format!("\nFallback forward: {}", v.fallback_count));
    }

    let mut html = format!(
        "<b>{icon} {title}</b>\n\
        <blockquote>{quote}</blockquote>\n\
        <pre>{}\n{}\n{}</pre>",
        format_kv("Terkirim", &v.run.totals.sent.to_string()),
        format_kv("Gagal", &v.run.totals.failed.to_string()),
        format_kv("Dilewati", &v.run.totals.skipped.to_string()),
    );

    let mut failed_by_reason: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for res in &v.run.results {
        if res.status == "failed" {
            let reason = res.error.clone().unwrap_or_else(|| "UNKNOWN".to_string());
            let name = v
                .group_titles
                .get(&res.group_id)
                .cloned()
                .unwrap_or_else(|| res.group_id.to_string());
            failed_by_reason.entry(reason).or_default().push(name);
        }
    }

    if !failed_by_reason.is_empty() {
        let mut lines = Vec::new();
        let total_reasons = failed_by_reason.len();
        for (reason, names) in failed_by_reason.iter().take(10) {
            let sample = names
                .iter()
                .take(2)
                .map(|n| escape_html(&truncate_chars(n, 20)))
                .collect::<Vec<_>>()
                .join(", ");
            let extra = if names.len() > 2 {
                format!(" +{}", names.len() - 2)
            } else {
                String::new()
            };
            lines.push(format!(
                "• <code>{}</code> ({}): {sample}{extra}",
                escape_html(reason),
                names.len()
            ));
        }
        if total_reasons > 10 {
            lines.push(format!("<i>+{} alasan lainnya</i>", total_reasons - 10));
        }
        html.push_str(&format!(
            "\n\n<b>{ICON_ERR} Ringkasan Gagal</b>\n{}",
            lines.join("\n")
        ));
    }

    if !v.auto_blacklisted.is_empty() {
        let mut bl_lines = Vec::new();
        for (title, reason) in v.auto_blacklisted.iter().take(10) {
            bl_lines.push(format!(
                "• {} (<code>{}</code>)",
                escape_html(&truncate_chars(title, 28)),
                escape_html(reason)
            ));
        }
        if v.auto_blacklisted.len() > 10 {
            bl_lines.push(format!(
                "<i>+{} grup lainnya</i>",
                v.auto_blacklisted.len() - 10
            ));
        }
        html.push_str(&format!(
            "\n\n<b>{ICON_WARN} Auto-Blacklist</b>\n{}",
            bl_lines.join("\n")
        ));
    }

    render_style(style, html)
}

pub fn groups(
    style: UiStyle,
    slice: &[GroupEntry],
    bl_ids: &HashSet<i64>,
    page: usize,
    total_pages: usize,
    total_count: usize,
) -> String {
    if total_count == 0 {
        return action_info(
            style,
            "Daftar Grup Kosong",
            "Jalankan /sync untuk mengambil daftar grup.",
        );
    }

    let start_no = (page - 1) * crate::groups::PAGE_SIZE + 1;
    let mut rows = vec![format!(
        "{} {} {} {}",
        pad_right("No", 3),
        pad_right("Grup", 20),
        pad_right("Tip", 3),
        pad_right("St", 4)
    )];

    for (idx, g) in slice.iter().enumerate() {
        let no = pad_left(&(start_no + idx).to_string(), 3);
        let name = pad_right(&sanitize_table_text(&g.title, 20), 20);
        let kind = match g.kind.as_str() {
            "supergroup" => "sup",
            "channel" => "chn",
            _ => "grp",
        };
        let st = if !g.active {
            "off"
        } else if bl_ids.contains(&g.id) {
            "BL"
        } else {
            "ok"
        };
        rows.push(format!("{no} {name} {kind} {}", pad_right(st, 4)));
    }

    let mut footer = format!("<i>Halaman {page}/{total_pages}");
    if page < total_pages {
        footer.push_str(&format!(" | ketik /groups {}", page + 1));
    }
    footer.push_str("</i>");

    let html = format!(
        "<b>{ICON_STATS} Daftar Grup ({total_count})</b>\n<pre>{}</pre>\n{footer}",
        rows.join("\n")
    );
    render_style(style, html)
}

pub fn blacklist(
    style: UiStyle,
    slice: &[BlacklistEntry],
    page: usize,
    total_pages: usize,
    total_count: usize,
) -> String {
    if total_count == 0 {
        return action_info(
            style,
            "Blacklist Kosong",
            "Belum ada grup yang diblacklist.",
        );
    }

    let start_no = (page - 1) * crate::groups::PAGE_SIZE + 1;
    let mut rows = vec![format!(
        "{} {} {} {}",
        pad_right("No", 3),
        pad_right("Grup", 13),
        pad_right("Src", 3),
        pad_right("Alasan", 12)
    )];

    for (idx, e) in slice.iter().enumerate() {
        let no = pad_left(&(start_no + idx).to_string(), 3);
        let name = pad_right(&sanitize_table_text(&e.title, 13), 13);
        let src = match e.source {
            BlSource::Manual => "man",
            BlSource::Auto => "aut",
        };
        let reason = pad_right(&sanitize_table_text(&e.reason, 12), 12);
        rows.push(format!("{no} {name} {src} {reason}"));
    }

    let mut footer = format!("<i>Halaman {page}/{total_pages}");
    if page < total_pages {
        footer.push_str(&format!(" | ketik /listbl {}", page + 1));
    }
    footer.push_str("</i>");

    let html = format!(
        "<b>{ICON_WARN} Daftar Blacklist ({total_count})</b>\n<pre>{}</pre>\n{footer}",
        rows.join("\n")
    );
    render_style(style, html)
}

pub fn jobs(style: UiStyle, list: &[Job]) -> String {
    if list.is_empty() {
        return action_info(
            style,
            "Job Terjadwal Kosong",
            "Gunakan /schedule &lt;durasi&gt;.",
        );
    }

    let mut rows = vec![format!(
        "{} {} {} {} {}",
        pad_right("ID", 3),
        pad_right("St", 4),
        pad_right("Intv", 5),
        pad_right("Mod", 3),
        pad_right("Next(WIB)", 11)
    )];

    for j in list {
        let id = pad_left(&format!("#{}", j.id), 3);
        let st = match j.state {
            JobState::Scheduled => "schd",
            JobState::Running => "run",
            JobState::Paused => "paus",
            JobState::Done => "done",
            JobState::Cancelled => "cncl",
        };
        let intv = match j.kind {
            JobKind::Once => "once".to_string(),
            JobKind::Interval { minutes } => format!("{minutes}m"),
        };
        let mode = match j.mode {
            SendMode::Copy => "cpy",
            SendMode::Forward => "fwd",
        };
        let next = j
            .next_run_at
            .map(|t| to_wib(t).format("%m-%d %H:%M").to_string())
            .unwrap_or_else(|| "-".to_string());
        rows.push(format!(
            "{id} {} {} {mode} {}",
            pad_right(st, 4),
            pad_right(&intv, 5),
            pad_right(&next, 11)
        ));
    }

    let html = format!(
        "<b>{ICON_STATS} Daftar Job ({})</b>\n<pre>{}</pre>",
        list.len(),
        rows.join("\n")
    );
    render_style(style, html)
}

pub fn history(style: UiStyle, runs: &[Run], limit: usize) -> String {
    if runs.is_empty() {
        return action_info(
            style,
            "Riwayat Kosong",
            "Belum ada broadcast yang tercatat.",
        );
    }

    let count = limit.max(1).min(runs.len());
    let mut rows = vec![format!(
        "{} {} {} {} {}",
        pad_right("Run", 12),
        pad_right("St", 4),
        pad_left("Ok", 3),
        pad_left("Err", 3),
        pad_left("Skp", 3)
    )];

    for r in runs.iter().rev().take(count) {
        let run_short = sanitize_table_text(&r.run_id, 12);
        let st = match r.status.as_str() {
            "completed" => "ok",
            "cancelled" => "cncl",
            "running" => "run",
            _ => "abrt",
        };
        rows.push(format!(
            "{} {} {} {} {}",
            pad_right(&run_short, 12),
            pad_right(st, 4),
            pad_left(&r.totals.sent.to_string(), 3),
            pad_left(&r.totals.failed.to_string(), 3),
            pad_left(&r.totals.skipped.to_string(), 3),
        ));
    }

    let html = format!(
        "<b>{ICON_STATS} Riwayat ({count} Terakhir)</b>\n<pre>{}</pre>",
        rows.join("\n")
    );
    render_style(style, html)
}

pub fn action_ok(style: UiStyle, title: &str, detail: &str) -> String {
    let html = format!(
        "<b>{ICON_OK} {}</b>\n<i>{}</i>",
        escape_html(title),
        escape_html(detail)
    );
    render_style(style, html)
}

pub fn action_info(style: UiStyle, title: &str, detail: &str) -> String {
    let html = format!(
        "<b>{ICON_INFO} {}</b>\n<i>{}</i>",
        escape_html(title),
        escape_html(detail)
    );
    render_style(style, html)
}

pub fn action_warn(style: UiStyle, title: &str, detail: &str) -> String {
    let html = format!(
        "<b>{ICON_WARN} {}</b>\n<i>{}</i>",
        escape_html(title),
        escape_html(detail)
    );
    render_style(style, html)
}

pub fn alert(style: UiStyle, icon: &str, title: &str, cause: &str, action: &str) -> String {
    let html = format!(
        "<b>{icon} {}</b>\nPenyebab: {}\nLangkah: <i>{}</i>",
        escape_html(title),
        escape_html(cause),
        escape_html(action)
    );
    render_style(style, html)
}

fn format_kv(label: &str, value: &str) -> String {
    let l = pad_right(label, 12);
    let r = pad_left(value, TABLE_MAX_WIDTH - 13);
    format!("{l} {r}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::GroupResult;
    use chrono::Utc;

    #[test]
    fn plain_mode_contains_no_html_tags() {
        for out in [
            help(UiStyle::Plain),
            action_ok(UiStyle::Plain, "Tersimpan", "Detail aman"),
            alert(
                UiStyle::Plain,
                ICON_ABORT,
                "Dihentikan",
                "PEER_FLOOD",
                "Tunggu 24 jam",
            ),
        ] {
            assert!(!out.contains("<b>"));
            assert!(!out.contains("<pre>"));
            assert!(!out.contains("<blockquote>"));
        }
    }

    #[test]
    fn table_lines_stay_within_34_chars() {
        let groups_data = vec![GroupEntry {
            id: -1001,
            title: "Grup Promosi Sangat Panjang Sekali".into(),
            username: Some("promo".into()),
            kind: "supergroup".into(),
            packed: "0".repeat(32),
            members: None,
            active: true,
        }];
        let bl = HashSet::new();
        let out = groups(UiStyle::Plain, &groups_data, &bl, 1, 1, 1);
        for line in out.lines().skip(1) {
            if !line.starts_with("Halaman") {
                assert!(
                    line.chars().count() <= TABLE_MAX_WIDTH,
                    "baris melebihi 34 char: {line}"
                );
            }
        }
    }

    #[test]
    fn snapshots_cover_empty_single_and_many_items() {
        let st = Settings::default();
        let empty_bl = HashSet::new();
        assert!(groups(UiStyle::Rich, &[], &empty_bl, 1, 1, 0).contains("Kosong"));
        assert!(blacklist(UiStyle::Rich, &[], 1, 1, 0).contains("Kosong"));
        assert!(jobs(UiStyle::Rich, &[]).contains("Kosong"));
        assert!(history(UiStyle::Rich, &[], 5).contains("Kosong"));

        let active = ActiveProgress {
            run_id: "20261205T100000-1".into(),
            job_id: Some(1),
            done: 5,
            total: 10,
            totals: Totals {
                sent: 4,
                failed: 1,
                skipped: 0,
            },
            avg_delay_secs: 5,
        };
        let status_out = status(
            UiStyle::Rich,
            &StatusView {
                account: "akun1",
                state: RunState::Running,
                progress: Some(&active),
                active_groups: 12,
                total_groups: 15,
                blacklist_count: 2,
                scheduled_jobs: 1,
                settings: &st,
                sent_today: 40,
            },
        );
        assert!(status_out.contains("▓▓▓▓▓░░░░░"));
        assert!(status_out.contains("5/10 (50%)"));

        let mut titles = BTreeMap::new();
        titles.insert(-1001, "Grup <Uji>".to_string());
        let run = Run {
            run_id: "20261205T100000-0".into(),
            job_id: None,
            started_at: Utc::now(),
            finished_at: Some(Utc::now()),
            status: "completed".into(),
            totals: Totals {
                sent: 2,
                failed: 1,
                skipped: 0,
            },
            results: vec![GroupResult {
                group_id: -1001,
                status: "failed".into(),
                error: Some("CHAT_WRITE_FORBIDDEN".into()),
                at: Utc::now(),
            }],
        };
        let summary = run_summary(
            UiStyle::Rich,
            &RunSummaryView {
                run: &run,
                mode: SendMode::Copy,
                fallback_count: 1,
                group_titles: &titles,
                auto_blacklisted: &[("Grup <Uji>".into(), "CHAT_WRITE_FORBIDDEN".into())],
            },
        );
        assert!(summary.contains("Fallback forward: 1"));
        assert!(summary.contains("Grup &lt;Uji&gt;"));
        assert!(summary.contains("Auto-Blacklist"));
    }
}
