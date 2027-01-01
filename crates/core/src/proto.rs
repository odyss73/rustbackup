//! Messages between the service and its clients: one JSON line each way per connection.

use crate::config::Settings;
use crate::route::Route;
use chrono::{DateTime, Local};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobKind {
    Files,
    Image,
    Maintenance,
    Restore,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    /// No configuration yet.
    #[default]
    NeedsSetup,
    /// Set up, and waiting for the user to start the first backup.
    Ready,
    Idle,
    /// A backup is due but the NAS is not on this network.
    WaitingForNas,
    /// An older LaptopBackup job is still using the repository.
    WaitingForLegacy,
    /// The NAS rejected the login. Waits for a new one so the NAS does not block this PC.
    LoginFailed,
    Paused,
    /// Indexing what an interrupted run already stored.
    Recovering,
    Running,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Progress {
    pub percent: Option<f64>,
    pub files_done: u64,
    pub files_total: u64,
    pub bytes_done: u64,
    pub bytes_total: u64,
    /// The total and the percentage are estimates.
    pub estimated: bool,
    /// Average over the last minute.
    pub bytes_per_second: f64,
    pub eta_seconds: Option<u64>,
    /// Read from disks and pipes by all processes of the job, where the system reports it.
    pub io_read: Option<u64>,
    pub io_read_per_second: f64,
    pub current: Vec<String>,
    pub errors: u64,
    /// Seconds without any progress at all.
    pub idle_seconds: u64,
    pub disk_priority: Option<u32>,
    /// Paused in place. It continues from this very point.
    pub held: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Job {
    pub kind: JobKind,
    pub started: DateTime<Local>,
    pub progress: Progress,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct History {
    pub files_ok: Option<DateTime<Local>>,
    pub image_ok: Option<DateTime<Local>>,
    pub maintenance_ok: Option<DateTime<Local>>,
    /// A run was cut off, so stored data may not be indexed yet.
    pub incomplete: bool,
    /// Started and not completed yet. These run again without waiting for their usual time.
    pub unfinished: Vec<JobKind>,
    /// Backups may run although none was completed here yet.
    pub started: bool,
    /// What the last completed file backup covered. `None` before version 0.5.
    pub sources: Option<Vec<String>>,
    pub paused: bool,
    pub login_failed: bool,
    pub last_error: Option<String>,
    /// Files that could not be read in the last completed file backup.
    pub last_warnings: u64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Status {
    pub version: String,
    pub phase: Phase,
    pub job: Option<Job>,
    pub history: History,
    pub next_run: Option<DateTime<Local>>,
    pub nas_online: Option<bool>,
    /// Name of the way to the NAS from other networks, when one is loaded.
    pub route: Option<String>,
    pub storage_free: Option<u64>,
    pub storage_total: Option<u64>,
    pub on_ac_power: Option<bool>,
    pub keep_display_on: bool,
    /// An encryption password is stored, so another one must not replace it by accident.
    pub password_set: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Drive {
    pub root: String,
    pub label: String,
    /// Empty when Windows cannot read the drive, for example a Linux partition.
    pub file_system: String,
    pub total: u64,
    pub free: u64,
    pub included: bool,
    /// Part of the last completed backup.
    #[serde(default)]
    pub backed_up: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Snapshot {
    pub id: String,
    pub time: DateTime<chrono::FixedOffset>,
    #[serde(default)]
    pub hostname: String,
    #[serde(default)]
    pub paths: Vec<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub summary: Option<SnapshotSummary>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SnapshotSummary {
    pub total_files_processed: u64,
    pub total_bytes_processed: u64,
    pub data_added: u64,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum Request {
    Status,
    Settings,
    Drives,
    Snapshots,
    Log {
        kind: JobKind,
        lines: usize,
    },
    BackupNow {
        kind: JobKind,
    },
    Pause,
    Resume,
    /// `None` keeps the stored password. A new one is refused when it does not open the backups.
    Configure {
        settings: Box<Settings>,
        nas_password: Option<String>,
        repository_password: Option<String>,
    },
    /// Gives the existing backups a new encryption password.
    ChangePassword {
        new: String,
    },
    Restore {
        snapshot: String,
        folder: String,
        target: String,
    },
    /// Loads another way to the NAS, or removes it.
    SetRoute {
        route: Option<Box<Route>>,
    },
    /// Opens the repository through the route.
    TestRoute,
}

impl Request {
    /// These can expose files of other users or change what runs as LocalSystem.
    pub fn needs_admin(&self) -> bool {
        matches!(
            self,
            Self::Configure { .. }
                | Self::ChangePassword { .. }
                | Self::Restore { .. }
                | Self::Log { .. }
                | Self::SetRoute { .. }
                | Self::TestRoute
        )
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "reply", content = "data", rename_all = "snake_case")]
pub enum Response {
    Ok,
    Status(Box<Status>),
    Settings(Option<Box<Settings>>),
    Drives(Vec<Drive>),
    Snapshots(Vec<Snapshot>),
    Log(Vec<String>),
    NeedsAdmin,
    Error(String),
}
