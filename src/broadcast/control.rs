use crate::models::Totals;
use std::fmt;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::watch;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunState {
    Idle,
    Running,
    Paused,
    Cancelled,
}

impl fmt::Display for RunState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = match self {
            Self::Idle => "idle",
            Self::Running => "running",
            Self::Paused => "paused",
            Self::Cancelled => "cancelled",
        };
        write!(f, "{s}")
    }
}

#[derive(Clone, Debug)]
pub struct ActiveProgress {
    pub run_id: String,
    pub job_id: Option<u32>,
    pub done: usize,
    pub total: usize,
    pub totals: Totals,
    pub avg_delay_secs: u64,
}

impl ActiveProgress {
    pub fn eta_secs(&self) -> u64 {
        let remaining = self.total.saturating_sub(self.done) as u64;
        remaining.saturating_mul(self.avg_delay_secs.max(1))
    }
}

#[derive(Clone)]
pub struct Control {
    tx: watch::Sender<RunState>,
    rx: watch::Receiver<RunState>,
    progress: Arc<Mutex<Option<ActiveProgress>>>,
}

impl Default for Control {
    fn default() -> Self {
        Self::new()
    }
}

impl Control {
    pub fn new() -> Self {
        let (tx, rx) = watch::channel(RunState::Idle);
        Self {
            tx,
            rx,
            progress: Arc::new(Mutex::new(None)),
        }
    }

    pub fn state(&self) -> RunState {
        *self.rx.borrow()
    }

    pub fn set(&self, state: RunState) {
        let _ = self.tx.send(state);
    }

    pub fn set_progress(&self, info: Option<ActiveProgress>) {
        if let Ok(mut guard) = self.progress.lock() {
            *guard = info;
        }
    }

    pub fn progress(&self) -> Option<ActiveProgress> {
        self.progress.lock().ok().and_then(|g| g.clone())
    }

    pub fn pause(&self) -> bool {
        if self.state() == RunState::Paused {
            return false;
        }
        self.set(RunState::Paused);
        true
    }

    pub fn resume(&self, run_active: bool) -> bool {
        if self.state() != RunState::Paused {
            return false;
        }
        let next = if run_active {
            RunState::Running
        } else {
            RunState::Idle
        };
        self.set(next);
        true
    }

    pub fn cancel(&self, run_active: bool) -> bool {
        if !run_active && matches!(self.state(), RunState::Idle | RunState::Cancelled) {
            return false;
        }
        if run_active {
            self.set(RunState::Cancelled);
            true
        } else {
            false
        }
    }

    /// Menahan loop saat Paused; mengembalikan Err(()) saat Cancelled.
    pub async fn checkpoint(&self) -> Result<(), ()> {
        let mut rx = self.rx.clone();
        loop {
            let state = *rx.borrow();
            match state {
                RunState::Cancelled => return Err(()),
                RunState::Paused => {
                    if rx.changed().await.is_err() {
                        return Err(());
                    }
                }
                RunState::Idle | RunState::Running => return Ok(()),
            }
        }
    }

    /// Tidur yang segera berhenti saat Cancelled dan menghormati Paused saat selesai.
    pub async fn sleep(&self, duration: Duration) -> Result<(), ()> {
        if self.state() == RunState::Cancelled {
            return Err(());
        }
        let mut rx = self.rx.clone();
        tokio::select! {
            _ = tokio::time::sleep(duration) => self.checkpoint().await,
            _ = async {
                loop {
                    if rx.changed().await.is_err() {
                        break;
                    }
                    if *rx.borrow() == RunState::Cancelled {
                        break;
                    }
                }
            } => Err(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_transitions_handle_pause_resume_and_cancel() {
        let ctrl = Control::new();
        assert_eq!(ctrl.state(), RunState::Idle);
        assert!(!ctrl.resume(false));
        assert!(!ctrl.cancel(false));

        ctrl.set(RunState::Running);
        assert!(ctrl.pause());
        assert_eq!(ctrl.state(), RunState::Paused);
        assert!(!ctrl.pause());

        assert!(ctrl.resume(true));
        assert_eq!(ctrl.state(), RunState::Running);

        assert!(ctrl.pause());
        assert!(ctrl.cancel(true));
        assert_eq!(ctrl.state(), RunState::Cancelled);

        ctrl.set(RunState::Idle);
        assert!(ctrl.pause());
        assert!(ctrl.resume(false));
        assert_eq!(ctrl.state(), RunState::Idle);
    }

    #[tokio::test]
    async fn checkpoint_blocks_while_paused_then_resumes_or_cancels() {
        let ctrl = Control::new();
        ctrl.set(RunState::Running);
        ctrl.pause();

        let ctrl_resume = ctrl.clone();
        let handle = tokio::spawn(async move { ctrl_resume.checkpoint().await });
        tokio::task::yield_now().await;
        assert!(!handle.is_finished());

        ctrl.resume(true);
        assert_eq!(handle.await.unwrap(), Ok(()));

        ctrl.pause();
        let ctrl_cancel = ctrl.clone();
        let handle2 = tokio::spawn(async move { ctrl_cancel.checkpoint().await });
        tokio::task::yield_now().await;
        ctrl.cancel(true);
        assert_eq!(handle2.await.unwrap(), Err(()));
    }

    #[tokio::test(start_paused = true)]
    async fn sleep_completes_normally_and_aborts_on_cancel() {
        let ctrl = Control::new();
        ctrl.set(RunState::Running);

        let ctrl_ok = ctrl.clone();
        let h_ok = tokio::spawn(async move { ctrl_ok.sleep(Duration::from_secs(10)).await });
        tokio::time::advance(Duration::from_secs(10)).await;
        assert_eq!(h_ok.await.unwrap(), Ok(()));

        let ctrl_cancel = ctrl.clone();
        let h_cancel =
            tokio::spawn(async move { ctrl_cancel.sleep(Duration::from_secs(60)).await });
        tokio::time::advance(Duration::from_secs(2)).await;
        ctrl.cancel(true);
        assert_eq!(h_cancel.await.unwrap(), Err(()));
    }
}
