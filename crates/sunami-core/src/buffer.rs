use std::collections::HashMap;

use sunami_proto::{BufferId, BufferLifecycle, InputMode, RuntimeGen, StorageContext};

use crate::history::HistoryTree;

/// Metadata for the latest offscreen frame pushed to `sunamid` for a buffer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrameMeta {
    pub runtime_gen: RuntimeGen,
    pub shm_name: String,
    pub byte_len: usize,
    pub width_px: u32,
    pub height_px: u32,
    pub seq: u64,
}

/// Durable browser buffer owning identity, immutable storage context, history tree,
/// modes, and an optional live `PageRuntime` generation token.
#[derive(Debug, Clone)]
pub struct WebBuffer {
    pub id: BufferId,
    pub context: StorageContext,
    pub history: HistoryTree,
    /// Defaults and explicit toggles. Only this list survives a session restore.
    pub base_modes: Vec<String>,
    /// Effective modes for the current document, including URL rules.
    pub modes: Vec<String>,
    pub reader_origin_url: Option<String>,
    pub css_keys: HashMap<String, String>,
    pub title: String,
    pub url: String,
    pub is_pinned: bool,
    pub zoom: f64,
    pub loading: bool,
    pub progress: u8,
    pub lifecycle: BufferLifecycle,
    pub active_runtime: Option<RuntimeGen>,
    pub(crate) cursor: String,
    pub next_gen: u64,
    pub last_active_at: i64,
    pub last_frame: Option<FrameMeta>,
    pub editable_focused: bool,
    pub input_mode: InputMode,
    pub is_devtools: bool,
}

impl WebBuffer {
    pub fn new(
        id: BufferId,
        context: StorageContext,
        url: impl Into<String>,
        default_modes: Vec<String>,
        now: i64,
        default_input_mode: InputMode,
    ) -> Self {
        let url = url.into();
        let history = HistoryTree::new(&url, "", now);
        Self {
            id,
            context,
            history,
            base_modes: default_modes.clone(),
            modes: default_modes,
            reader_origin_url: None,
            css_keys: HashMap::new(),
            title: url.clone(),
            url,
            is_pinned: false,
            zoom: 1.0,
            loading: false,
            progress: 0,
            lifecycle: BufferLifecycle::Unloaded,
            active_runtime: None,
            cursor: "default".into(),
            next_gen: 1,
            last_active_at: now,
            last_frame: None,
            editable_focused: false,
            input_mode: default_input_mode,
            is_devtools: false,
        }
    }

    pub fn from_restored(
        id: BufferId,
        context: StorageContext,
        history: HistoryTree,
        modes: Vec<String>,
        is_pinned: bool,
        now: i64,
        default_input_mode: InputMode,
    ) -> Self {
        let current = history.current().clone();
        let title = if current.title.is_empty() {
            current.url.clone()
        } else {
            current.title
        };
        Self {
            id,
            context,
            history,
            base_modes: modes.clone(),
            modes,
            reader_origin_url: None,
            css_keys: HashMap::new(),
            title,
            url: current.url,
            is_pinned,
            zoom: 1.0,
            loading: false,
            progress: 0,
            lifecycle: BufferLifecycle::Unloaded,
            active_runtime: None,
            cursor: "default".into(),
            next_gen: 1,
            last_active_at: now,
            last_frame: None,
            editable_focused: false,
            input_mode: default_input_mode,
            is_devtools: false,
        }
    }

    /// Allocates a new monotonic `RuntimeGen` and enters `Loading`.
    pub fn begin_load(&mut self) -> RuntimeGen {
        let runtime_gen = RuntimeGen(self.next_gen);
        self.next_gen += 1;
        self.active_runtime = Some(runtime_gen);
        self.cursor = "default".into();
        self.lifecycle = BufferLifecycle::Loading;
        self.loading = true;
        self.progress = 5;
        self.css_keys.clear();
        runtime_gen
    }

    /// Generation-token guard rejecting stale callbacks from prior runtimes.
    pub fn accept_event(&self, runtime_gen: RuntimeGen) -> bool {
        self.active_runtime == Some(runtime_gen)
    }

    pub fn update_load_state(&mut self, runtime_gen: RuntimeGen, loading: bool, progress: u8) -> bool {
        if !self.accept_event(runtime_gen) {
            return false;
        }
        self.loading = loading;
        self.progress = progress;
        if !loading {
            self.lifecycle = BufferLifecycle::Live;
        }
        true
    }

    pub fn mark_crashed(&mut self, runtime_gen: RuntimeGen, reason: impl Into<String>) -> bool {
        if !self.accept_event(runtime_gen) {
            return false;
        }
        self.active_runtime = None;
        self.loading = false;
        self.progress = 0;
        self.editable_focused = false;
        self.css_keys.clear();
        self.lifecycle = BufferLifecycle::Crashed {
            reason: reason.into(),
        };
        true
    }

    pub fn suspend(&mut self) -> Option<RuntimeGen> {
        let prev = self.active_runtime.take()?;
        self.loading = false;
        self.progress = 0;
        self.editable_focused = false;
        self.css_keys.clear();
        self.lifecycle = BufferLifecycle::Suspended;
        Some(prev)
    }

    pub fn begin_close(&mut self) -> Option<RuntimeGen> {
        let prev = self.active_runtime.take();
        self.loading = false;
        self.css_keys.clear();
        self.lifecycle = if prev.is_some() {
            BufferLifecycle::Unloading
        } else {
            BufferLifecycle::Closed
        };
        prev
    }

    pub fn mark_closed(&mut self) {
        self.active_runtime = None;
        self.lifecycle = BufferLifecycle::Closed;
    }

    pub fn has_mode(&self, name: &str) -> bool {
        self.modes.iter().any(|m| m == name)
    }

    pub fn enable_mode(&mut self, name: impl Into<String>) -> bool {
        let name = name.into();
        if !self.base_modes.contains(&name) {
            self.base_modes.push(name.clone());
        }
        if self.has_mode(&name) {
            false
        } else {
            self.modes.push(name);
            true
        }
    }

    pub fn disable_mode(&mut self, name: &str) -> bool {
        self.base_modes.retain(|m| m != name);
        let before = self.modes.len();
        self.modes.retain(|m| m != name);
        self.modes.len() != before
    }
}
