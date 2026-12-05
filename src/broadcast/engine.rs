use crate::broadcast::control::{ActiveProgress, Control, RunState};
use crate::broadcast::payload::{send_payload, Payload, SendOutcome};
use crate::broadcast::report::NotifyMsg;
use crate::errors::{classify, retry_delay, Outcome};
use crate::groups::{add_blacklist_entry, decode_peer_ref};
use crate::models::{
    to_wib, BlSource, BlacklistEntry, BlacklistFile, GroupEntry, GroupResult, GroupsFile,
    HistoryFile, Run, SendMode, Settings, Totals,
};
use crate::storage::JsonStore;
use crate::ui::theme::{ICON_ABORT, ICON_WARN};
use crate::ui::views::{self, RunSummaryView};
use anyhow::{bail, Result};
use chrono::{DateTime, NaiveDate, Utc};
use grammers_client::Client;
use grammers_session::types::PeerRef;
use rand::Rng;
use std::collections::{BTreeMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;

pub const MAX_HISTORY_RUNS: usize = 100;

struct ActiveRunGuard {
    flag: Arc<AtomicBool>,
    control: Control,
}

impl Drop for ActiveRunGuard {
    fn drop(&mut self) {
        self.flag.store(false, Ordering::SeqCst);
        self.control.set_progress(None);
        if matches!(
            self.control.state(),
            RunState::Running | RunState::Cancelled
        ) {
            self.control.set(RunState::Idle);
        }
    }
}

pub struct Engine {
    pub client: Client,
    pub control: Control,
    pub settings: JsonStore<Settings>,
    pub groups: JsonStore<GroupsFile>,
    pub blacklist: JsonStore<BlacklistFile>,
    pub history: JsonStore<HistoryFile>,
    pub notify: mpsc::UnboundedSender<NotifyMsg>,
    pub active_run: Arc<AtomicBool>,
}

impl Engine {
    pub fn try_acquire_run(active_run: &Arc<AtomicBool>) -> Result<()> {
        if active_run
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            bail!("broadcast lain sedang berjalan untuk akun ini");
        }
        Ok(())
    }

    pub async fn run_acquired(
        &self,
        job_id: Option<u32>,
        payload: Payload,
        mode: SendMode,
        dry_run: bool,
    ) -> Result<Run> {
        let _guard = ActiveRunGuard {
            flag: Arc::clone(&self.active_run),
            control: self.control.clone(),
        };

        if self.control.state() != RunState::Paused {
            self.control.set(RunState::Running);
        }

        let st = self.settings.read(|s| s.clone()).await;
        let groups = self.groups.read(|g| g.groups.clone()).await;
        let blacklist = self.blacklist.read(|b| b.entries.clone()).await;
        let (targets, skipped_bl) = select_targets(&groups, &blacklist);

        let started = Utc::now();
        let started_wib = to_wib(started);
        let today = started_wib.date_naive();
        let sent_before_run = self.history.read(|h| daily_sent_for_date(h, today)).await;

        let mut run = Run {
            run_id: format!(
                "{}-{}",
                started_wib.format("%Y%m%dT%H%M%S"),
                job_id.unwrap_or(0)
            ),
            job_id,
            started_at: started,
            finished_at: None,
            status: "running".to_string(),
            totals: Totals::default(),
            results: Vec::with_capacity(targets.len() + skipped_bl.len()),
        };

        for g in &skipped_bl {
            record_result(&mut run, g.id, "skipped", Some("blacklisted".to_string()));
        }

        let initial = run.clone();
        self.history
            .update(|h| upsert_history_run(h, initial, MAX_HISTORY_RUNS))
            .await?;

        let total = targets.len();
        let avg_delay = (st.delay_min_secs + st.delay_max_secs) / 2;
        self.control.set_progress(Some(ActiveProgress {
            run_id: run.run_id.clone(),
            job_id,
            done: 0,
            total,
            totals: run.totals.clone(),
            avg_delay_secs: avg_delay,
        }));

        let group_titles: BTreeMap<i64, String> =
            groups.iter().map(|g| (g.id, g.title.clone())).collect();
        let mut auto_blacklisted: Vec<(String, String)> = Vec::new();

        let _ = self.notify.send(NotifyMsg::ProgressStart(views::progress(
            st.ui_style,
            &run.run_id,
            0,
            total,
            &run.totals,
            (total as u64).saturating_mul(avg_delay.max(1)),
            dry_run,
        )));

        let mut fallback_count = 0usize;
        for (i, g) in targets.iter().enumerate() {
            if self.control.checkpoint().await.is_err() {
                run.status = "cancelled".to_string();
                break;
            }

            if dry_run {
                record_result(&mut run, g.id, "skipped", Some("dry-run".to_string()));
                self.update_progress(&run, i + 1, total, avg_delay);
                continue;
            }

            if sent_before_run.saturating_add(run.totals.sent) >= st.daily_send_limit {
                run.status = "aborted".to_string();
                let _ = self.notify.send(NotifyMsg::Post(views::alert(
                    st.ui_style,
                    ICON_WARN,
                    "Batas Harian Tercapai",
                    &format!("Terkirim hari ini mencapai {}", st.daily_send_limit),
                    "Tunggu pergantian hari WIB atau naikkan daily_send_limit.",
                )));
                break;
            }

            match decode_peer_ref(&g.packed) {
                Ok(peer_ref) => match self.send_with_retry(peer_ref, &payload, mode, &st).await {
                    Ok(SendOutcome::Sent) => {
                        record_result(&mut run, g.id, "sent", None);
                    }
                    Ok(SendOutcome::SentFallbackForward) => {
                        fallback_count += 1;
                        record_result(&mut run, g.id, "sent", Some("fallback_forward".to_string()));
                    }
                    Err(SendErr::Cancelled) => {
                        run.status = "cancelled".to_string();
                        break;
                    }
                    Err(SendErr::Outcome(Outcome::AutoBlacklist(reason))) => {
                        self.add_auto_blacklist(g, &reason).await?;
                        auto_blacklisted.push((g.title.clone(), reason.clone()));
                        record_result(&mut run, g.id, "failed", Some(reason));
                    }
                    Err(SendErr::Outcome(Outcome::AbortAll(reason))) => {
                        record_result(&mut run, g.id, "failed", Some(reason.clone()));
                        run.status = "aborted".to_string();
                        let _ = self.notify.send(NotifyMsg::Post(views::alert(
                            st.ui_style,
                            ICON_ABORT,
                            "Broadcast Dihentikan",
                            &reason,
                            "Hentikan pengiriman sementara; akun kemungkinan terkena batas spam.",
                        )));
                        break;
                    }
                    Err(SendErr::Outcome(Outcome::SlowMode(secs))) => {
                        record_result(
                            &mut run,
                            g.id,
                            "skipped",
                            Some(format!("SLOW_MODE_WAIT_{secs}")),
                        );
                    }
                    Err(SendErr::Outcome(Outcome::FloodWait(secs))) => {
                        record_result(&mut run, g.id, "failed", Some(format!("FLOOD_WAIT_{secs}")));
                        run.status = "aborted".to_string();
                        let _ = self.notify.send(NotifyMsg::Post(views::alert(
                            st.ui_style,
                            ICON_ABORT,
                            "Broadcast Dihentikan",
                            &format!("FLOOD_WAIT_{secs} melebihi batas atau gagal retry"),
                            "Tunggu masa flood selesai sebelum menjalankan broadcast lagi.",
                        )));
                        break;
                    }
                    Err(SendErr::Outcome(Outcome::Transient(e) | Outcome::Failed(e))) => {
                        record_result(&mut run, g.id, "failed", Some(e));
                    }
                },
                Err(e) => {
                    record_result(&mut run, g.id, "failed", Some(e.to_string()));
                }
            }

            self.update_progress(&run, i + 1, total, avg_delay);

            if st.progress_every_n > 0 && (i + 1) % st.progress_every_n == 0 && i + 1 < total {
                let snapshot = run.clone();
                let _ = self
                    .history
                    .update(|h| upsert_history_run(h, snapshot, MAX_HISTORY_RUNS))
                    .await;
                let eta = (total.saturating_sub(i + 1) as u64).saturating_mul(avg_delay.max(1));
                let _ = self.notify.send(NotifyMsg::ProgressUpdate(views::progress(
                    st.ui_style,
                    &run.run_id,
                    i + 1,
                    total,
                    &run.totals,
                    eta,
                    dry_run,
                )));
            }

            if i + 1 < total {
                let delay = random_delay_secs(st.delay_min_secs, st.delay_max_secs);
                if self
                    .control
                    .sleep(Duration::from_secs(delay))
                    .await
                    .is_err()
                {
                    run.status = "cancelled".to_string();
                    break;
                }
            }
        }

        if run.status == "running" {
            run.status = "completed".to_string();
        }
        run.finished_at = Some(Utc::now());
        let sent_in_run = run.totals.sent;
        let saved = run.clone();
        self.history
            .update(|h| {
                add_daily_sent(h, today, sent_in_run);
                upsert_history_run(h, saved, MAX_HISTORY_RUNS);
            })
            .await?;

        let summary_text = views::run_summary(
            st.ui_style,
            &RunSummaryView {
                run: &run,
                mode,
                fallback_count,
                group_titles: &group_titles,
                auto_blacklisted: &auto_blacklisted,
            },
        );
        let _ = self.notify.send(NotifyMsg::ProgressFinish(summary_text));

        Ok(run)
    }

    fn update_progress(&self, run: &Run, done: usize, total: usize, avg_delay_secs: u64) {
        self.control.set_progress(Some(ActiveProgress {
            run_id: run.run_id.clone(),
            job_id: run.job_id,
            done,
            total,
            totals: run.totals.clone(),
            avg_delay_secs,
        }));
    }

    async fn send_with_retry(
        &self,
        target: PeerRef,
        payload: &Payload,
        mode: SendMode,
        st: &Settings,
    ) -> std::result::Result<SendOutcome, SendErr> {
        let mut attempt = 0u32;
        loop {
            match send_payload(&self.client, target, payload, mode).await {
                Ok(out) => return Ok(out),
                Err(err) => {
                    let outcome = classify(&err);
                    if let Some(delay) = retry_delay(
                        &outcome,
                        attempt,
                        st.max_flood_wait_secs,
                        st.max_slowmode_wait_secs,
                    ) {
                        attempt += 1;
                        tracing::warn!(
                            error = %outcome,
                            attempt,
                            wait_secs = delay.as_secs(),
                            "menunggu sebelum retry kirim"
                        );
                        if self.control.sleep(delay).await.is_err() {
                            return Err(SendErr::Cancelled);
                        }
                        continue;
                    }
                    return Err(SendErr::Outcome(outcome));
                }
            }
        }
    }

    async fn add_auto_blacklist(&self, g: &GroupEntry, reason: &str) -> Result<()> {
        let added = self
            .blacklist
            .update(|b| {
                add_blacklist_entry(
                    b,
                    g.id,
                    g.title.clone(),
                    reason.to_string(),
                    BlSource::Auto,
                    Utc::now(),
                )
            })
            .await?;
        if added {
            tracing::warn!(group_id = g.id, reason, "grup masuk auto-blacklist");
        }
        Ok(())
    }
}

enum SendErr {
    Outcome(Outcome),
    Cancelled,
}

pub fn daily_sent_for_date(history: &HistoryFile, today: NaiveDate) -> u32 {
    let today_str = today.format("%Y-%m-%d").to_string();
    if history.daily_date.as_deref() == Some(today_str.as_str()) {
        return history.daily_sent;
    }
    history
        .runs
        .iter()
        .flat_map(|r| r.results.iter())
        .filter(|res| res.status == "sent" && res.at.date_naive() == today)
        .count() as u32
}

pub fn add_daily_sent(history: &mut HistoryFile, today: NaiveDate, sent_delta: u32) {
    let today_str = today.format("%Y-%m-%d").to_string();
    if history.daily_date.as_deref() == Some(today_str.as_str()) {
        history.daily_sent = history.daily_sent.saturating_add(sent_delta);
    } else {
        let existing = daily_sent_for_date(history, today);
        history.daily_date = Some(today_str);
        history.daily_sent = existing.saturating_add(sent_delta);
    }
}

pub fn select_targets(
    groups: &[GroupEntry],
    blacklist: &[BlacklistEntry],
) -> (Vec<GroupEntry>, Vec<GroupEntry>) {
    let bl_ids: HashSet<i64> = blacklist.iter().map(|e| e.group_id).collect();
    let mut eligible = Vec::new();
    let mut skipped_bl = Vec::new();

    for g in groups {
        if !g.active || g.kind == "channel" {
            continue;
        }
        if bl_ids.contains(&g.id) {
            skipped_bl.push(g.clone());
        } else {
            eligible.push(g.clone());
        }
    }

    (eligible, skipped_bl)
}

pub fn random_delay_secs(min: u64, max: u64) -> u64 {
    if min >= max {
        return min;
    }
    rand::thread_rng().gen_range(min..=max)
}

pub fn record_result(run: &mut Run, group_id: i64, status: &str, error: Option<String>) {
    match status {
        "sent" => run.totals.sent += 1,
        "failed" => run.totals.failed += 1,
        _ => run.totals.skipped += 1,
    }
    run.results.push(GroupResult {
        group_id,
        status: status.to_string(),
        error,
        at: Utc::now(),
    });
}

pub fn upsert_history_run(history: &mut HistoryFile, run: Run, max_runs: usize) {
    if let Some(existing) = history.runs.iter_mut().find(|r| r.run_id == run.run_id) {
        *existing = run;
    } else {
        history.runs.push(run);
    }
    if history.runs.len() > max_runs {
        let excess = history.runs.len() - max_runs;
        history.runs.drain(0..excess);
    }
}

pub fn recover_history_on_startup(history: &mut HistoryFile, now: DateTime<Utc>) -> usize {
    let mut recovered = 0usize;
    for run in history.runs.iter_mut() {
        if run.status == "running" {
            run.status = "aborted".to_string();
            run.finished_at = Some(now);
            recovered += 1;
        }
    }
    recovered
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_group(id: i64, kind: &str, active: bool) -> GroupEntry {
        GroupEntry {
            id,
            title: format!("Grup {id}"),
            username: None,
            kind: kind.to_string(),
            packed: "0".repeat(32),
            members: None,
            active,
        }
    }

    #[test]
    fn selects_active_non_channel_non_blacklisted_targets() {
        let groups = vec![
            make_group(-1, "group", true),
            make_group(-2, "supergroup", true),
            make_group(-3, "channel", true),
            make_group(-4, "supergroup", false),
            make_group(-5, "supergroup", true),
        ];
        let bl = vec![BlacklistEntry {
            group_id: -5,
            title: "Grup -5".into(),
            reason: "manual".into(),
            source: BlSource::Manual,
            added_at: Utc::now(),
        }];

        let (eligible, skipped) = select_targets(&groups, &bl);
        let eligible_ids: Vec<i64> = eligible.iter().map(|g| g.id).collect();
        let skipped_ids: Vec<i64> = skipped.iter().map(|g| g.id).collect();

        assert_eq!(eligible_ids, vec![-1, -2]);
        assert_eq!(skipped_ids, vec![-5]);
    }

    #[test]
    fn random_delay_stays_within_bounds() {
        for _ in 0..50 {
            let d = random_delay_secs(3, 7);
            assert!((3..=7).contains(&d));
        }
        assert_eq!(random_delay_secs(5, 5), 5);
        assert_eq!(random_delay_secs(8, 3), 8);
    }

    #[test]
    fn records_results_and_totals() {
        let mut run = Run {
            run_id: "r1".into(),
            job_id: None,
            started_at: Utc::now(),
            finished_at: None,
            status: "completed".into(),
            totals: Totals::default(),
            results: vec![],
        };

        record_result(&mut run, -1, "sent", None);
        record_result(&mut run, -2, "failed", Some("ERR".into()));
        record_result(&mut run, -3, "skipped", Some("blacklisted".into()));

        assert_eq!(
            run.totals,
            Totals {
                sent: 1,
                failed: 1,
                skipped: 1,
            }
        );
        assert_eq!(run.results.len(), 3);
    }

    #[test]
    fn trims_history_to_max_runs() {
        let mut history = HistoryFile::default();
        for i in 0..105 {
            upsert_history_run(
                &mut history,
                Run {
                    run_id: format!("run-{i}"),
                    job_id: None,
                    started_at: Utc::now(),
                    finished_at: None,
                    status: "completed".into(),
                    totals: Totals::default(),
                    results: vec![],
                },
                MAX_HISTORY_RUNS,
            );
        }
        assert_eq!(history.runs.len(), 100);
        assert_eq!(history.runs.first().unwrap().run_id, "run-5");
        assert_eq!(history.runs.last().unwrap().run_id, "run-104");
    }

    #[test]
    fn recovers_interrupted_running_history_as_aborted() {
        let mut history = HistoryFile::default();
        let now = Utc::now();
        upsert_history_run(
            &mut history,
            Run {
                run_id: "run-crash".into(),
                job_id: Some(1),
                started_at: now,
                finished_at: None,
                status: "running".into(),
                totals: Totals::default(),
                results: vec![],
            },
            MAX_HISTORY_RUNS,
        );
        upsert_history_run(
            &mut history,
            Run {
                run_id: "run-ok".into(),
                job_id: None,
                started_at: now,
                finished_at: Some(now),
                status: "completed".into(),
                totals: Totals::default(),
                results: vec![],
            },
            MAX_HISTORY_RUNS,
        );

        assert_eq!(recover_history_on_startup(&mut history, now), 1);
        assert_eq!(history.runs[0].status, "aborted");
        assert_eq!(history.runs[0].finished_at, Some(now));
        assert_eq!(history.runs[1].status, "completed");
    }

    #[test]
    fn tracks_daily_send_limit_across_runs_and_resets_next_day() {
        let mut history = HistoryFile::default();
        let day1 = NaiveDate::from_ymd_opt(2026, 12, 5).unwrap();
        let day2 = NaiveDate::from_ymd_opt(2026, 12, 6).unwrap();

        assert_eq!(daily_sent_for_date(&history, day1), 0);
        add_daily_sent(&mut history, day1, 40);
        add_daily_sent(&mut history, day1, 25);
        assert_eq!(daily_sent_for_date(&history, day1), 65);

        assert_eq!(daily_sent_for_date(&history, day2), 0);
        add_daily_sent(&mut history, day2, 10);
        assert_eq!(daily_sent_for_date(&history, day2), 10);
    }

    #[test]
    fn auto_blacklist_is_idempotent() {
        let mut bl = BlacklistFile::default();
        let now = Utc::now();
        assert!(add_blacklist_entry(
            &mut bl,
            -1001,
            "Grup A".into(),
            "CHAT_WRITE_FORBIDDEN".into(),
            BlSource::Auto,
            now
        ));
        assert!(!add_blacklist_entry(
            &mut bl,
            -1001,
            "Grup A".into(),
            "CHAT_RESTRICTED".into(),
            BlSource::Auto,
            now
        ));
        assert_eq!(bl.entries.len(), 1);
    }
}
