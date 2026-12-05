use crate::account::Ctx;
use crate::broadcast::control::RunState;
use crate::broadcast::engine::Engine;
use crate::broadcast::payload::{decode_entities, resolve_album_messages, Payload};
use crate::broadcast::report::NotifyMsg;
use crate::groups::decode_peer_ref;
use crate::models::{Content, Job, JobKind, JobState, JobsFile};
use crate::ui::theme::{ICON_ERR, ICON_WARN};
use crate::ui::views;
use anyhow::{anyhow, Result};
use chrono::{DateTime, Duration, Utc};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use tokio::sync::watch;
use tokio::task::JoinHandle;

pub fn compute_next_run(
    run_started_at: DateTime<Utc>,
    minutes: u64,
    now: DateTime<Utc>,
) -> DateTime<Utc> {
    let step = Duration::minutes(minutes.max(1) as i64);
    let mut next = run_started_at + step;
    while next <= now {
        next += step;
    }
    next
}

/// Mengembalikan job `running` ke `scheduled` setelah restart dan menormalkan
/// `next_run_at` yang terlewat agar hanya dieksekusi sekali.
pub fn recover_jobs_on_startup(jobs: &mut JobsFile, now: DateTime<Utc>) -> usize {
    let mut recovered = 0usize;
    for job in jobs.jobs.iter_mut() {
        if job.state == JobState::Running {
            job.state = JobState::Scheduled;
            recovered += 1;
        }
        if job.state == JobState::Scheduled {
            if let Some(next) = job.next_run_at {
                if next < now {
                    job.next_run_at = Some(now);
                    recovered += 1;
                }
            } else if matches!(job.kind, JobKind::Interval { .. }) {
                job.next_run_at = Some(now);
                recovered += 1;
            }
        }
    }
    recovered
}

pub fn find_due_job(jobs: &JobsFile, now: DateTime<Utc>) -> Option<Job> {
    jobs.jobs
        .iter()
        .find(|j| j.state == JobState::Scheduled && j.next_run_at.is_some_and(|t| t <= now))
        .cloned()
}

pub fn advance_job_after_run(job: &mut Job, run_started_at: DateTime<Utc>, now: DateTime<Utc>) {
    if job.state == JobState::Cancelled {
        job.next_run_at = None;
        return;
    }
    match job.kind {
        JobKind::Interval { minutes } => {
            job.state = JobState::Scheduled;
            job.next_run_at = Some(compute_next_run(run_started_at, minutes, now));
        }
        JobKind::Once => {
            job.state = JobState::Done;
            job.next_run_at = None;
        }
    }
}

pub fn cancel_all_interval_jobs(jobs: &mut JobsFile) -> usize {
    let before = jobs.jobs.len();
    jobs.jobs.retain(|j| {
        !(matches!(j.kind, JobKind::Interval { .. })
            && matches!(
                j.state,
                JobState::Scheduled | JobState::Running | JobState::Paused
            ))
    });
    before - jobs.jobs.len()
}

async fn resolve_job_payload(ctx: &Ctx, job: &Job) -> Result<Payload> {
    match &job.content {
        Content::Text { text, entities_tl } => Ok(Payload::Text {
            text: text.clone(),
            entities: decode_entities(entities_tl),
        }),
        Content::ReplyRef {
            peer_packed,
            message_id,
            caption_override,
            caption_entities_tl,
        } => {
            let from = decode_peer_ref(peer_packed)?;
            let fetched = ctx.client.get_messages_by_id(from, &[*message_id]).await?;
            let source_msg = fetched
                .into_iter()
                .next()
                .flatten()
                .ok_or_else(|| anyhow!("pesan sumber untuk job #{} tidak ditemukan", job.id))?;
            if caption_override.is_none() && source_msg.grouped_id().is_some() {
                let mut album = resolve_album_messages(&ctx.client, from, source_msg).await?;
                if album.len() >= 2 {
                    return Ok(Payload::Album { msgs: album, from });
                }
                if let Some(single) = album.pop() {
                    return Ok(Payload::Source {
                        msg: Box::new(single),
                        from,
                        caption_override: None,
                    });
                }
                return Err(anyhow!(
                    "pesan sumber untuk job #{} tidak ditemukan",
                    job.id
                ));
            }
            let cap = caption_override
                .as_ref()
                .map(|c| (c.clone(), decode_entities(caption_entities_tl)));
            Ok(Payload::Source {
                msg: Box::new(source_msg),
                from,
                caption_override: cap,
            })
        }
    }
}

pub async fn run_scheduler(ctx: Arc<Ctx>, mut shutdown: watch::Receiver<bool>) {
    let now = Utc::now();
    match ctx.jobs.update(|j| recover_jobs_on_startup(j, now)).await {
        Ok(n) if n > 0 => {
            tracing::info!(account = %ctx.name, recovered = n, "recovery job selesai");
        }
        Err(e) => {
            tracing::error!(account = %ctx.name, error = %e, "gagal recovery jobs.json");
        }
        _ => {}
    }

    let mut active_job_task: Option<JoinHandle<()>> = None;
    let mut tick = tokio::time::interval(std::time::Duration::from_secs(10));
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
            _ = tick.tick() => {}
            _ = ctx.schedule_wake.notified() => {}
        }

        if let Some(h) = &active_job_task {
            if h.is_finished() {
                if let Some(done) = active_job_task.take() {
                    let _ = done.await;
                }
            }
        }

        if ctx.control.state() == RunState::Paused {
            continue;
        }

        let now = Utc::now();
        let due = ctx.jobs.read(|j| find_due_job(j, now)).await;
        let Some(job) = due else {
            continue;
        };

        if ctx.active_run.load(Ordering::SeqCst) {
            tracing::warn!(
                account = %ctx.name,
                job_id = job.id,
                "jadwal job dilewati karena broadcast sebelumnya masih berjalan"
            );
            let style = ctx.settings.read(|s| s.ui_style).await;
            let _ = ctx.notify.send(NotifyMsg::Post(views::action_warn(
                style,
                &format!("Job #{} Dilewati", job.id),
                "Broadcast sebelumnya masih berjalan.",
            )));
            let _ = ctx
                .jobs
                .update(|j| {
                    if let Some(x) = j.jobs.iter_mut().find(|x| x.id == job.id) {
                        advance_job_after_run(x, now, now);
                    }
                })
                .await;
            continue;
        }

        if Engine::try_acquire_run(&ctx.active_run).is_err() {
            continue;
        }

        let run_started_at = Utc::now();
        let _ = ctx
            .jobs
            .update(|j| {
                if let Some(x) = j.jobs.iter_mut().find(|x| x.id == job.id) {
                    x.state = JobState::Running;
                    x.last_run_at = Some(run_started_at);
                }
            })
            .await;

        let ctx_run = Arc::clone(&ctx);
        active_job_task = Some(tokio::spawn(async move {
            let engine = ctx_run.engine();
            match resolve_job_payload(&ctx_run, &job).await {
                Ok(payload) => {
                    if let Err(e) = engine
                        .run_acquired(Some(job.id), payload, job.mode, false)
                        .await
                    {
                        tracing::error!(account = %ctx_run.name, job_id = job.id, error = %e, "eksekusi job gagal");
                        let style = ctx_run.settings.read(|s| s.ui_style).await;
                        let _ = ctx_run.notify.send(NotifyMsg::Post(views::alert(
                            style,
                            ICON_ERR,
                            &format!("Job #{} Gagal", job.id),
                            &e.to_string(),
                            "Periksa log server atau jalankan /status.",
                        )));
                    }
                }
                Err(e) => {
                    ctx_run.active_run.store(false, Ordering::SeqCst);
                    tracing::error!(account = %ctx_run.name, job_id = job.id, error = %e, "gagal resolve konten job");
                    let style = ctx_run.settings.read(|s| s.ui_style).await;
                    let _ = ctx_run.notify.send(NotifyMsg::Post(views::alert(
                        style,
                        ICON_WARN,
                        &format!("Job #{} Gagal Memuat Sumber", job.id),
                        &e.to_string(),
                        "Pastikan pesan sumber belum dihapus lalu buat ulang job jika perlu.",
                    )));
                }
            }

            let finished = Utc::now();
            let _ = ctx_run
                .jobs
                .update(|j| {
                    if let Some(x) = j.jobs.iter_mut().find(|x| x.id == job.id) {
                        advance_job_after_run(x, run_started_at, finished);
                    }
                })
                .await;
        }));
    }

    if let Some(handle) = active_job_task {
        let _ = tokio::time::timeout(std::time::Duration::from_secs(5), handle).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::SendMode;

    fn sample_interval_job(id: u32, state: JobState, next: Option<DateTime<Utc>>) -> Job {
        Job {
            id,
            kind: JobKind::Interval { minutes: 60 },
            content: Content::Text {
                text: "promo".into(),
                entities_tl: Vec::new(),
            },
            mode: SendMode::Copy,
            state,
            created_at: Utc::now(),
            last_run_at: None,
            next_run_at: next,
        }
    }

    #[test]
    fn computes_stable_next_run_from_start_time() {
        let start = DateTime::parse_from_rfc3339("2026-12-05T10:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let now_fast = DateTime::parse_from_rfc3339("2026-12-05T10:12:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let next = compute_next_run(start, 60, now_fast);
        assert_eq!(
            next,
            DateTime::parse_from_rfc3339("2026-12-05T11:00:00Z")
                .unwrap()
                .with_timezone(&Utc)
        );

        let now_overrun = DateTime::parse_from_rfc3339("2026-12-05T12:15:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let next2 = compute_next_run(start, 60, now_overrun);
        assert_eq!(
            next2,
            DateTime::parse_from_rfc3339("2026-12-05T13:00:00Z")
                .unwrap()
                .with_timezone(&Utc)
        );
    }

    #[test]
    fn recovers_running_and_missed_jobs_without_catchup_storm() {
        let now = DateTime::parse_from_rfc3339("2026-12-05T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let past = now - Duration::hours(3);
        let future = now + Duration::minutes(30);

        let mut file = JobsFile {
            version: 1,
            next_id: 3,
            jobs: vec![
                sample_interval_job(1, JobState::Running, Some(past)),
                sample_interval_job(2, JobState::Scheduled, Some(future)),
            ],
        };

        let recovered = recover_jobs_on_startup(&mut file, now);
        assert!(recovered >= 1);
        assert_eq!(file.jobs[0].state, JobState::Scheduled);
        assert_eq!(file.jobs[0].next_run_at, Some(now));
        assert_eq!(file.jobs[1].next_run_at, Some(future));

        let due = find_due_job(&file, now).unwrap();
        assert_eq!(due.id, 1);

        // Setelah dijalankan sekali, jadwal berikutnya loncat ke masa depan.
        advance_job_after_run(&mut file.jobs[0], now, now + Duration::seconds(5));
        assert!(file.jobs[0].next_run_at.unwrap() > now);
        assert!(find_due_job(&file, now + Duration::seconds(5)).is_none());
    }

    #[test]
    fn anti_overlap_and_cancel_all_intervals() {
        let now = Utc::now();
        let mut file = JobsFile {
            version: 1,
            next_id: 3,
            jobs: vec![
                sample_interval_job(1, JobState::Scheduled, Some(now - Duration::seconds(5))),
                sample_interval_job(2, JobState::Done, None),
            ],
        };

        assert_eq!(find_due_job(&file, now).map(|j| j.id), Some(1));
        advance_job_after_run(&mut file.jobs[0], now, now);
        assert!(find_due_job(&file, now).is_none());

        let removed = cancel_all_interval_jobs(&mut file);
        assert_eq!(removed, 1);
        assert_eq!(file.jobs.len(), 1);
        assert_eq!(file.jobs[0].id, 2);
    }
}
