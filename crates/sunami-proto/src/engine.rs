use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::types::{
    BufferId, HeadingItem, HintItem, KeyCode, Modifiers, MouseEvent, PixelRect, ProxyConfig,
    RuntimeGen, ViewportSpec,
};

/// Input forwarded to an Electron `WebContents`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum EngineInputEvent {
    KeyDown {
        code: KeyCode,
        modifiers: Modifiers,
        repeat: bool,
    },
    KeyUp {
        code: KeyCode,
        modifiers: Modifiers,
    },
    Mouse {
        mouse: MouseEvent,
    },
    MouseLeave,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DownloadAction {
    Reveal { path: String },
    Cancel { id: String },
    Retry { id: String, partition: String, url: String, source: Option<BufferId> },
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct InspectorSpec {
    pub buffer_id: BufferId,
    pub runtime_gen: RuntimeGen,
    pub target_id: BufferId,
    pub target_gen: RuntimeGen,
    pub viewport: ViewportSpec,
    pub gpu_osr: bool,
    pub max_fps: u32,
}

/// Commands sent from `sunamid` to `sunami-engine` over framed stdio IPC.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum EngineRequest {
    CreateRuntime {
        req_id: u64,
        buffer_id: BufferId,
        runtime_gen: RuntimeGen,
        partition: String,
        permission_profile: Option<String>,
        allowed_permissions: Vec<(String, String, String)>,
        url: String,
        viewport: ViewportSpec,
        #[serde(default)]
        user_agent: Option<String>,
        gpu_osr: bool,
        max_fps: u32,
        blocker_enabled: bool,
        no_script_enabled: bool,
        #[serde(default)]
        allow_partial: bool,
    },
    ControlDownload { req_id: u64, action: DownloadAction },
    AdoptPopup { req_id: u64, popup_id: u64, buffer_id: Option<BufferId>, runtime_gen: RuntimeGen },
    ReleasePartition { req_id: u64, partition: String },
    DestroyRuntime {
        req_id: u64,
        buffer_id: BufferId,
        runtime_gen: RuntimeGen,
    },
    Navigate {
        buffer_id: BufferId,
        runtime_gen: RuntimeGen,
        url: String,
    },
    HistoryStep {
        buffer_id: BufferId,
        runtime_gen: RuntimeGen,
        delta: i32,
    },
    Reload {
        buffer_id: BufferId,
        runtime_gen: RuntimeGen,
        ignore_cache: bool,
    },
    RequestFullFrame { buffer_id: BufferId, runtime_gen: RuntimeGen },
    FrameConsumed { buffer_id: BufferId, runtime_gen: RuntimeGen, seq: u64 },
    ResizeViewport {
        buffer_id: BufferId,
        runtime_gen: RuntimeGen,
        viewport: ViewportSpec,
    },
    SetPainting {
        buffer_id: BufferId,
        runtime_gen: RuntimeGen,
        enabled: bool,
        #[serde(default)]
        allow_partial: bool,
    },
    SendInput {
        buffer_id: BufferId,
        runtime_gen: RuntimeGen,
        input: EngineInputEvent,
    },
    InsertText {
        buffer_id: BufferId,
        runtime_gen: RuntimeGen,
        text: String,
    },
    QueryHints {
        req_id: u64,
        buffer_id: BufferId,
        runtime_gen: RuntimeGen,
        chars: String,
    },
    FilterHints {
        buffer_id: BufferId,
        runtime_gen: RuntimeGen,
        matching_hint_ids: Vec<u32>,
    },
    ClearHints {
        buffer_id: BufferId,
        runtime_gen: RuntimeGen,
    },
    ClickHint {
        buffer_id: BufferId,
        runtime_gen: RuntimeGen,
        hint_id: u32,
        new_tab: bool,
    },
    QueryHeadings {
        req_id: u64,
        buffer_id: BufferId,
        runtime_gen: RuntimeGen,
    },
    QuerySelection {
        req_id: u64,
        buffer_id: BufferId,
        runtime_gen: RuntimeGen,
    },
    ScrollToY {
        buffer_id: BufferId,
        runtime_gen: RuntimeGen,
        y_px: f64,
    },
    ScrollBy {
        buffer_id: BufferId,
        runtime_gen: RuntimeGen,
        dx: f64,
        dy: f64,
    },
    ExtractReader {
        req_id: u64,
        buffer_id: BufferId,
        runtime_gen: RuntimeGen,
    },
    SetZoom {
        buffer_id: BufferId,
        runtime_gen: RuntimeGen,
        factor: f64,
    },
    FindInPage {
        buffer_id: BufferId,
        runtime_gen: RuntimeGen,
        text: String,
        forward: bool,
        match_case: bool,
        find_next: bool,
        stop: bool,
    },
    ExecuteScript {
        req_id: u64,
        buffer_id: BufferId,
        runtime_gen: RuntimeGen,
        js: String,
    },
    InsertCss {
        req_id: u64,
        buffer_id: BufferId,
        runtime_gen: RuntimeGen,
        css: String,
    },
    RemoveCss {
        req_id: u64,
        buffer_id: BufferId,
        runtime_gen: RuntimeGen,
        css_key: String,
    },
    SetPartitionProxy {
        req_id: u64,
        partition: String,
        config: ProxyConfig,
    },
    RespondDocumentPolicy {
        req_id: u64,
        policy: DocumentPolicy,
    },
    SetNoScript {
        buffer_id: BufferId,
        runtime_gen: RuntimeGen,
        enabled: bool,
    },
    UpdateBlockerRules {
        rules: Vec<String>,
    },
    SetBlockerEnabled {
        buffer_id: BufferId,
        runtime_gen: RuntimeGen,
        enabled: bool,
    },
    RespondPermission {
        req_id: u64,
        allow: bool,
        remember: bool,
    },
    RespondDialog {
        req_id: u64,
        accept: bool,
        prompt_text: Option<String>,
    },
    RespondFileChooser {
        req_id: u64,
        files: Vec<PathBuf>,
    },
    #[serde(rename = "set_devtools_theme")]
    SetDevToolsTheme {
        req_id: u64,
        buffer_id: BufferId,
        runtime_gen: RuntimeGen,
        dark: bool,
    },
    #[serde(rename = "create_devtools")]
    CreateDevTools {
        req_id: u64,
        #[serde(flatten)]
        inspector: InspectorSpec,
    },
    #[serde(rename = "list_devtools_targets")]
    ListDevToolsTargets {
        req_id: u64,
    },
    QuerySleepReadiness {
        req_id: u64,
        buffer_id: BufferId,
        runtime_gen: RuntimeGen,
    },
    Shutdown,
}

/// A missing override leaves the buffer's manual preference in force.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocumentPolicy {
    pub blocker: Option<bool>,
    pub no_script: Option<bool>,
    pub start_scripts: Vec<String>,
    pub end_scripts: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DevToolsTarget {
    pub buffer_id: BufferId,
    pub runtime_gen: RuntimeGen,
    pub id: String,
    pub title: String,
    pub url: String,
    pub web_socket_debugger_url: Option<String>,
    pub devtools_frontend_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SleepReadiness {
    pub safe_to_sleep: bool,
    pub audible: bool,
    pub media_capture: bool,
    pub dirty_form: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReaderContent {
    pub title: String,
    pub byline: String,
    pub html: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JsDialogKind {
    Alert,
    Confirm,
    Prompt,
    BeforeUnload,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DownloadState {
    InProgress,
    Completed,
    Cancelled,
    Interrupted,
}

fn default_display_scale() -> f64 {
    1.0
}

/// Asynchronous events and RPC replies sent from `sunami-engine` to `sunamid`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum EngineEvent {
    DocumentPolicyRequested {
        req_id: u64,
        url: String,
    },
    EngineReady {
        pid: u32,
        debug_port: u16,
        gpu_osr: bool,
        #[serde(default = "default_display_scale")]
        display_scale: f64,
    },
    CommandResponse {
        req_id: u64,
        ok: bool,
        payload: serde_json::Value,
        error: Option<String>,
    },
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
    NavigationCommitted {
        buffer_id: BufferId,
        runtime_gen: RuntimeGen,
        url: String,
        is_in_page: bool,
    },
    LoadStateChanged {
        buffer_id: BufferId,
        runtime_gen: RuntimeGen,
        loading: bool,
        progress: u8,
        error: Option<String>,
    },
    TitleUpdated {
        buffer_id: BufferId,
        runtime_gen: RuntimeGen,
        title: String,
    },
    CursorChanged {
        buffer_id: BufferId,
        runtime_gen: RuntimeGen,
        cursor: String,
    },
    ContextMenuRequested {
        buffer_id: BufferId,
        runtime_gen: RuntimeGen,
        link_url: String,
        selection: String,
        editable: bool,
    },
    PopupClosed { buffer_id: BufferId, runtime_gen: RuntimeGen },
    OpenPopupRequested {
        popup_id: Option<u64>,
        parent_buffer_id: BufferId,
        runtime_gen: RuntimeGen,
        url: String,
        disposition: String,
        partition: String,
    },
    EditableFocusChanged {
        buffer_id: BufferId,
        runtime_gen: RuntimeGen,
        is_editable: bool,
        tag: String,
    },
    PermissionRequested {
        req_id: u64,
        buffer_id: BufferId,
        runtime_gen: RuntimeGen,
        origin: String,
        embedder: String,
        permission: String,
    },
    DialogRequested {
        req_id: u64,
        buffer_id: BufferId,
        runtime_gen: RuntimeGen,
        kind: JsDialogKind,
        message: String,
        default_text: Option<String>,
    },
    FileChooserRequested {
        req_id: u64,
        buffer_id: BufferId,
        runtime_gen: RuntimeGen,
        multiple: bool,
        accept: Vec<String>,
    },
    DownloadStarted {
        retry_of: Option<String>,
        download_id: String,
        buffer_id: BufferId,
        url: String,
        filename: String,
        total_bytes: Option<u64>,
        save_path: String,
    },
    DownloadProgress {
        download_id: String,
        received_bytes: u64,
        total_bytes: Option<u64>,
        state: DownloadState,
    },
    FindResult {
        buffer_id: BufferId,
        runtime_gen: RuntimeGen,
        active_match: u32,
        total_matches: u32,
        final_update: bool,
    },
    RuntimeCrashed {
        buffer_id: BufferId,
        runtime_gen: RuntimeGen,
        reason: String,
        exit_code: i32,
    },
    RuntimeDestroyed {
        buffer_id: BufferId,
        runtime_gen: RuntimeGen,
    },
}

/// Typed helper wrapper for `QueryHints` response payloads.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HintsPayload {
    pub hints: Vec<HintItem>,
}

/// Typed helper wrapper for `QueryHeadings` response payloads.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HeadingsPayload {
    pub headings: Vec<HeadingItem>,
}

/// Typed helper wrapper for `QuerySelection` response payloads.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SelectionPayload {
    pub text: String,
}

/// Typed helper wrapper for `ListDevToolsTargets` response payloads.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DevToolsTargetsPayload {
    pub targets: Vec<DevToolsTarget>,
}
