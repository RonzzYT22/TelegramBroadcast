use chrono::{DateTime, FixedOffset, Utc};
use serde::{Deserialize, Serialize};

pub fn to_wib(dt: DateTime<Utc>) -> DateTime<FixedOffset> {
    match FixedOffset::east_opt(7 * 3600) {
        Some(wib) => dt.with_timezone(&wib),
        None => dt.fixed_offset(),
    }
}

fn v1() -> u32 {
    1
}

fn default_admin_chat() -> String {
    "me".to_string()
}

fn default_ui_style() -> UiStyle {
    UiStyle::Rich
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum UiStyle {
    #[default]
    Rich,
    Plain,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    #[serde(default = "v1")]
    pub version: u32,
    pub delay_min_secs: u64,
    pub delay_max_secs: u64,
    pub default_mode: SendMode,
    pub max_flood_wait_secs: u64,
    pub max_slowmode_wait_secs: u64,
    pub daily_send_limit: u32,
    pub progress_every_n: usize,
    #[serde(default = "default_admin_chat")]
    pub admin_chat: String,
    #[serde(default = "default_ui_style")]
    pub ui_style: UiStyle,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            version: 1,
            delay_min_secs: 3,
            delay_max_secs: 7,
            default_mode: SendMode::Copy,
            max_flood_wait_secs: 600,
            max_slowmode_wait_secs: 30,
            daily_send_limit: 1000,
            progress_every_n: 20,
            admin_chat: default_admin_chat(),
            ui_style: default_ui_style(),
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SendMode {
    Copy,
    Forward,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct GroupEntry {
    pub id: i64,
    pub title: String,
    pub username: Option<String>,
    pub kind: String,
    pub packed: String,
    pub members: Option<i32>,
    pub active: bool,
}

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct GroupsFile {
    #[serde(default = "v1")]
    pub version: u32,
    pub synced_at: Option<DateTime<Utc>>,
    pub groups: Vec<GroupEntry>,
}

impl Default for GroupsFile {
    fn default() -> Self {
        Self {
            version: 1,
            synced_at: None,
            groups: Vec::new(),
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct BlacklistEntry {
    pub group_id: i64,
    pub title: String,
    pub reason: String,
    pub source: BlSource,
    pub added_at: DateTime<Utc>,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum BlSource {
    Manual,
    Auto,
}

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct BlacklistFile {
    #[serde(default = "v1")]
    pub version: u32,
    pub entries: Vec<BlacklistEntry>,
}

impl Default for BlacklistFile {
    fn default() -> Self {
        Self {
            version: 1,
            entries: Vec::new(),
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum JobKind {
    Once,
    Interval { minutes: u64 },
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Content {
    Text {
        text: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        entities_tl: Vec<Vec<u8>>,
    },
    ReplyRef {
        peer_packed: String,
        message_id: i32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        caption_override: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        caption_entities_tl: Vec<Vec<u8>>,
    },
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum JobState {
    Scheduled,
    Running,
    Paused,
    Done,
    Cancelled,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Job {
    pub id: u32,
    pub kind: JobKind,
    pub content: Content,
    pub mode: SendMode,
    pub state: JobState,
    pub created_at: DateTime<Utc>,
    pub last_run_at: Option<DateTime<Utc>>,
    pub next_run_at: Option<DateTime<Utc>>,
}

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct JobsFile {
    #[serde(default = "v1")]
    pub version: u32,
    pub next_id: u32,
    pub jobs: Vec<Job>,
}

impl Default for JobsFile {
    fn default() -> Self {
        Self {
            version: 1,
            next_id: 1,
            jobs: Vec::new(),
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct GroupResult {
    pub group_id: i64,
    pub status: String,
    pub error: Option<String>,
    pub at: DateTime<Utc>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
pub struct Totals {
    pub sent: u32,
    pub failed: u32,
    pub skipped: u32,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Run {
    pub run_id: String,
    pub job_id: Option<u32>,
    pub started_at: DateTime<Utc>,
    pub finished_at: Option<DateTime<Utc>>,
    pub status: String,
    pub totals: Totals,
    pub results: Vec<GroupResult>,
}

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct HistoryFile {
    #[serde(default = "v1")]
    pub version: u32,
    #[serde(default)]
    pub daily_date: Option<String>,
    #[serde(default)]
    pub daily_sent: u32,
    pub runs: Vec<Run>,
}

impl Default for HistoryFile {
    fn default() -> Self {
        Self {
            version: 1,
            daily_date: None,
            daily_sent: 0,
            runs: Vec::new(),
        }
    }
}
