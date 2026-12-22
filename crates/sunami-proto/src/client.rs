use serde::{Deserialize, Serialize};

use crate::types::{
    BufferId, BufferLifecycle, CellRect, InputMode, InternalBufferKind, KeyEvent, MouseEvent,
    PaneId, PixelRect, RuntimeGen, StorageContext, WindowId,
};

pub const PROTOCOL_VERSION: u32 = 8;

/// Requests sent from a `sunami` TTY/CLI client to `sunamid`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClientRequest {
    Hello {
        protocol_version: u32,
    },
    AttachWindow {
        cols: u16,
        rows: u16,
        cell_w: u16,
        cell_h: u16,
        dpr: f64,
        initial_urls: Vec<String>,
        context: StorageContext,
        ssh_host: Option<String>,
        #[serde(default)]
        supports_patches: bool,
    },
    TerminalBackground { host: BufferId, dark: bool },
    DetachWindow,
    ResizeWindow {
        cols: u16,
        rows: u16,
        cell_w: u16,
        cell_h: u16,
        dpr: f64,
    },
    KeyInput(KeyEvent),
    TextInput {
        text: String,
    },
    MouseInput(MouseEvent),
    FocusChanged {
        focused: bool,
    },
    OpenUrls {
        urls: Vec<String>,
        context: StorageContext,
        background: bool,
    },
    RunCommand {
        command: String,
        args: Vec<String>,
        buffer_id: Option<BufferId>,
    },
    DaemonStatus,
    DaemonStop,
    ListBuffers,
    RefreshFrame {
        buffer_id: BufferId,
    },
    AckFrame {
        buffer_id: BufferId,
        seq: u64,
        shm_name: String,
    },
}

/// Events pushed from `sunamid` to connected `sunami` clients.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum DaemonEvent {
    HelloAck {
        protocol_version: u32,
        daemon_pid: u32,
    },
    WindowAttached {
        window_id: WindowId,
        snapshot: WindowRenderSnapshot,
    },
    RenderState(WindowRenderSnapshot),
    FrameReady {
        buffer_id: BufferId,
        runtime_gen: RuntimeGen,
        shm_name: String,
        byte_len: usize,
        width_px: u32,
        height_px: u32,
        seq: u64,
        #[serde(default)]
        dirty_rect: Option<PixelRect>,
    },
    ClipboardCopy {
        text: String,
        osc52: bool,
    },
    QueryBackground { host: BufferId },
    SetMouseCapture {
        enabled: bool,
    },
    SetPointerShape {
        cursor: String,
    },
    CommandResult {
        ok: bool,
        message: String,
        data: Option<serde_json::Value>,
    },
    DaemonStatusResult {
        pid: u32,
        engine_pid: Option<u32>,
        engine_alive: bool,
        #[serde(default)]
        gpu_osr: bool,
        #[serde(default)]
        recovery_paused: bool,
        buffers: usize,
        live_runtimes: usize,
        #[serde(default)]
        frames_in_flight: usize,
        #[serde(default)]
        frame_bytes_in_flight: usize,
        #[serde(default)]
        frames_deferred: u64,
        windows: usize,
        ssh_tunnels: usize,
    },
    BufferList {
        buffers: Vec<BufferSummary>,
    },
    Shutdown {
        reason: String,
    },
    Error {
        message: String,
    },
}

/// Public metadata for one buffer returned by `ClientRequest::ListBuffers`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BufferSummary {
    pub id: BufferId,
    pub url: String,
    pub title: String,
    pub context: StorageContext,
    pub lifecycle: BufferLifecycle,
    pub modes: Vec<String>,
    pub is_pinned: bool,
    pub is_devtools: bool,
}

/// Complete render snapshot of one terminal Window.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowRenderSnapshot {
    pub window_id: WindowId,
    pub cols: u16,
    pub rows: u16,
    pub focused_pane: PaneId,
    pub panes: Vec<PaneRenderSnapshot>,
    pub borders: Vec<BorderCell>,
    pub prompt: Option<PromptRenderSnapshot>,
    pub status_bar: StatusBarSnapshot,
}

/// Visual layout and contents for a single Pane.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaneRenderSnapshot {
    pub pane_id: PaneId,
    pub focused: bool,
    /// Full terminal grid cell rect owned by this pane.
    pub cell_rect: CellRect,
    /// Rows visible above the bottom-docked Prompt Buffer (used for non-reflowing crop).
    pub visible_rows: u16,
    /// Crop height in source image pixels corresponding to `visible_rows`.
    pub crop_height_px: u32,
    pub full_pixel_rect: PixelRect,
    pub content: PaneContentSnapshot,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "pane_type", rename_all = "snake_case")]
pub enum PaneContentSnapshot {
    Web {
        buffer_id: BufferId,
        lifecycle: BufferLifecycle,
        crash_reason: Option<String>,
        has_frame: bool,
    },
    Internal(InternalBufferRenderSnapshot),
}

/// Single 1-cell border glyph positioned between split panes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BorderCell {
    pub col: u16,
    pub row: u16,
    pub ch: char,
    pub focused: bool,
}

/// TUI rows rendered for an internal buffer (`*Buffers*`, `*Help*`, etc.).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InternalBufferRenderSnapshot {
    pub kind: InternalBufferKind,
    pub title: String,
    pub scroll_offset: usize,
    pub selected_line: usize,
    pub lines: Vec<String>,
}

/// Bottom-docked Prompt Buffer display state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromptRenderSnapshot {
    pub prompt_label: String,
    pub input: String,
    /// Byte offset in `input`, or `None` for a read-only header.
    pub cursor_pos: Option<usize>,
    pub total_candidates: usize,
    pub filtered_candidates: usize,
    /// Prompt height including the header and excluding the status bar.
    pub rows: u16,
    pub candidates: Vec<PromptCandidateSnapshot>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromptCandidateSnapshot {
    pub id: String,
    pub primary: String,
    pub secondary: String,
    pub source_label: String,
    pub marked: bool,
    pub selected: bool,
}

/// Global 1-row bottom status/echo bar snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatusBarSnapshot {
    pub input_mode: InputMode,
    pub context_badge: String,
    pub loading: bool,
    pub progress_pct: u8,
    pub title: String,
    pub url: String,
    pub active_modes: Vec<String>,
    pub mouse_enabled: bool,
    pub ssh_disconnected: bool,
    pub buffer_index: usize,
    pub buffer_count: usize,
    pub echo_message: Option<String>,
}
