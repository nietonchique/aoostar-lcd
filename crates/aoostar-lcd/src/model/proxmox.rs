//! Normalized Proxmox snapshots. Absent sections mean no fresh sample, not zero activity.
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    #[default]
    Pve,
    Pbs,
}

impl Kind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pve => "PVE",
            Self::Pbs => "PBS",
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct Proxmox {
    pub kind: Kind,
    pub node: String,
    pub resources: Option<Resources>,
    pub tasks: Option<Tasks>,
    pub cluster: Option<Cluster>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct Resources {
    pub guests: Vec<Guest>,
    pub storage: Vec<Storage>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct Guest {
    pub id: u32,
    pub kind: GuestKind,
    pub name: String,
    pub node: String,
    pub state: GuestState,
    pub cpu_percent: Option<f32>,
    pub mem_used: Option<u64>,
    pub mem_total: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum GuestKind {
    #[default]
    Vm,
    Lxc,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum GuestState {
    #[default]
    Unknown,
    Running,
    Stopped,
    Paused,
    Migrating,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct Storage {
    pub name: String,
    pub node: String,
    pub backend: String,
    pub available: Option<bool>,
    pub used: Option<u64>,
    pub total: Option<u64>,
}

impl Storage {
    pub fn used_percent(&self) -> Option<f32> {
        let total = self.total.filter(|&n| n > 0)?;
        Some(100.0 * self.used? as f32 / total as f32)
    }
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct Tasks {
    pub active: Vec<Task>,
    pub recent: Vec<Task>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct Task {
    pub kind: TaskKind,
    pub target: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub guest_id: Option<u32>,
    pub started_at: i64,
    pub ended_at: Option<i64>,
    pub result: Option<TaskResult>,
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Deserialize, Serialize,
)]
#[serde(rename_all = "snake_case")]
pub enum TaskKind {
    #[default]
    Other,
    Backup,
    Verify,
    Sync,
    Prune,
    Gc,
    Migration,
    Restore,
    Snapshot,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum TaskResult {
    #[default]
    Ok,
    Warning,
    Error,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct Cluster {
    pub name: String,
    pub quorate: Option<bool>,
    pub nodes: Vec<Node>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct Node {
    pub name: String,
    pub online: Option<bool>,
}
