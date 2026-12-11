use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use sunami_proto::{BufferId, PaneId, SplitAxis, StorageContext};

use crate::pane::{PaneNode, PaneState, PaneTarget, PaneTree};
use crate::history::HistoryTree;

pub const SESSION_SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SavedBuffer {
    pub id: BufferId,
    pub context: StorageContext,
    pub history: HistoryTree,
    pub modes: Vec<String>,
    pub is_pinned: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SavedWindow {
    pub context: StorageContext,
    pub layout: SavedPane,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum SavedPane {
    Buffer { id: BufferId, focused: bool },
    Split { axis: SplitAxis, ratio: f32, first: Box<Self>, second: Box<Self> },
}

impl SavedPane {
    pub fn from_node(node: &PaneNode, focused: PaneId) -> Option<Self> {
        match node {
            PaneNode::Leaf(leaf) => match leaf.target {
                PaneTarget::WebBuffer(id) => Some(Self::Buffer { id, focused: leaf.id == focused }),
                _ => None,
            },
            PaneNode::Split { axis, ratio, first, second } => Self::join(*axis, *ratio,
                Self::from_node(first, focused), Self::from_node(second, focused)),
        }
    }

    fn join(axis: SplitAxis, ratio: f32, first: Option<Self>, second: Option<Self>) -> Option<Self> {
        match (first, second) {
            (Some(first), Some(second)) => Some(Self::Split {
                axis, ratio, first: Box::new(first), second: Box::new(second),
            }),
            (only, None) | (None, only) => only,
        }
    }

    pub fn retained(self, keep: &impl Fn(BufferId) -> bool) -> Option<Self> {
        match self {
            Self::Buffer { id, .. } => keep(id).then_some(self),
            Self::Split { axis, ratio, first, second } =>
                Self::join(axis, ratio, first.retained(keep), second.retained(keep)),
        }
    }

    pub fn into_tree(self, mut alloc: impl FnMut() -> PaneId) -> PaneTree {
        fn build(pane: SavedPane, alloc: &mut impl FnMut() -> PaneId, focus: &mut Option<PaneId>) -> PaneNode {
            match pane {
                SavedPane::Buffer { id, focused } => {
                    let pane_id = alloc();
                    if focused { *focus = Some(pane_id); }
                    PaneNode::Leaf(PaneState::new(pane_id, PaneTarget::WebBuffer(id)))
                }
                SavedPane::Split { axis, ratio, first, second } => PaneNode::Split {
                    axis, ratio, first: Box::new(build(*first, alloc, focus)),
                    second: Box::new(build(*second, alloc, focus)),
                },
            }
        }
        let mut focus = None;
        let root = build(self, &mut alloc, &mut focus);
        PaneTree { focused_pane: focus.unwrap_or_else(|| root.first_leaf_id()), root }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionSnapshot {
    pub schema_version: u32,
    pub buffers: Vec<SavedBuffer>,
    #[serde(default)]
    pub windows: Vec<SavedWindow>,
    pub active_buffer_id: Option<BufferId>,
}

impl Default for SessionSnapshot {
    fn default() -> Self {
        Self {
            schema_version: SESSION_SCHEMA_VERSION,
            buffers: Vec::new(),
            active_buffer_id: None,
            windows: vec![],
        }
    }
}

/// Crash-safe atomic `session.json` manager with `.bak` rotation and corrupt set-aside.
#[derive(Debug, Clone)]
pub struct SessionStore {
    dir: PathBuf,
}

impl SessionStore {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    pub fn session_path(&self) -> PathBuf {
        self.dir.join("session.json")
    }

    pub fn backup_path(&self) -> PathBuf {
        self.dir.join("session.json.bak")
    }

    /// Writes `session.json.tmp` -> `fsync` -> rotates `session.json.bak` -> atomic `rename`.
    pub fn save(&self, snapshot: &SessionSnapshot) -> Result<()> {
        fs::create_dir_all(&self.dir)?;
        let sanitized = SessionSnapshot {
            schema_version: SESSION_SCHEMA_VERSION,
            buffers: snapshot
                .buffers
                .iter()
                .filter(|b| !b.context.is_ephemeral())
                .cloned()
                .collect(),
            active_buffer_id: snapshot.active_buffer_id.filter(|id|
                snapshot.buffers.iter().any(|b| b.id == *id && !b.context.is_ephemeral())),
            windows: snapshot.windows.iter().filter(|w| !w.context.is_ephemeral()).filter_map(|w| {
                let layout = w.layout.clone().retained(&|id|
                    snapshot.buffers.iter().any(|b| b.id == id && b.context == w.context))?;
                Some(SavedWindow { context: w.context.clone(), layout })
            }).collect(),
        };

        let bytes = serde_json::to_vec_pretty(&sanitized)?;
        let tmp_path = self.dir.join("session.json.tmp");
        {
            let mut file = File::create(&tmp_path)
                .with_context(|| format!("failed to create {}", tmp_path.display()))?;
            file.write_all(&bytes)?;
            file.sync_all()?;
        }

        let main_path = self.session_path();
        if main_path.exists() {
            let _ = fs::copy(&main_path, self.backup_path());
        }
        fs::rename(&tmp_path, &main_path)?;
        if !self.backup_path().exists() {
            let _ = fs::copy(&main_path, self.backup_path());
        }
        Ok(())
    }

    /// Loads session metadata safely. Corrupt or newer-schema files are set aside
    /// (`session.corrupt.<ts>.json`) and never silently overwritten.
    pub fn load(&self) -> (Option<SessionSnapshot>, Vec<String>) {
        let mut warnings = Vec::new();
        let main_path = self.session_path();
        if main_path.exists() {
            match Self::try_parse(&main_path) {
                Ok(snap) => return (Some(snap), warnings),
                Err(err) => {
                    let ts = Utc::now().timestamp();
                    let set_aside = self.dir.join(format!("session.corrupt.{ts}.json"));
                    let _ = fs::rename(&main_path, &set_aside);
                    warnings.push(format!(
                        "Set aside unreadable/newer session to {}: {err}",
                        set_aside.display()
                    ));
                }
            }
        }

        let bak_path = self.backup_path();
        if bak_path.exists() {
            match Self::try_parse(&bak_path) {
                Ok(snap) => {
                    warnings.push("Recovered session from session.json.bak".to_string());
                    return (Some(snap), warnings);
                }
                Err(err) => {
                    warnings.push(format!("Backup session.json.bak unreadable: {err}"));
                }
            }
        }

        (None, warnings)
    }

    fn try_parse(path: &Path) -> Result<SessionSnapshot> {
        let raw = fs::read_to_string(path)?;
        let snap: SessionSnapshot = serde_json::from_str(&raw)?;
        if snap.schema_version > SESSION_SCHEMA_VERSION {
            anyhow::bail!(
                "unsupported schema_version {} (supported <= {SESSION_SCHEMA_VERSION})",
                snap.schema_version
            );
        }
        Ok(snap)
    }
}
