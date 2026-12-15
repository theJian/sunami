use std::fmt;

use serde::{Deserialize, Serialize};

/// Durable identifier for any buffer tracked by `sunamid`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct BufferId(pub u64);

impl fmt::Display for BufferId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// Identifier for an attached terminal window (`sunami` client).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct WindowId(pub u64);

/// Identifier for a leaf pane inside a window's split tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct PaneId(pub u64);

/// Identifier for a node inside a buffer's branching history tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct HistoryNodeId(pub u64);

/// Monotonic per-buffer generation token guarding against stale async engine callbacks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct RuntimeGen(pub u64);

/// Immutable storage partition assigned to a `WebBuffer` at creation.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum StorageContext {
    Profile { name: String },
    Private { id: String },
    Ssh { host: String, session_id: String },
}

impl StorageContext {
    /// Returns the Electron session partition string for this context.
    pub fn partition_name(&self) -> String {
        match self {
            Self::Profile { name } => format!("persist:profile_{}", partition_token(name)),
            Self::Private { id } => format!("private_{}", partition_token(id)),
            Self::Ssh { host, session_id } => {
                format!("ssh_{}.{}", partition_token(host), partition_token(session_id))
            }
        }
    }

    /// Returns whether this context must be excluded from all disk persistence.
    pub fn is_private(&self) -> bool {
        matches!(self, Self::Private { .. })
    }

    /// Returns whether this context carries ephemeral storage cleared on close.
    pub fn is_ephemeral(&self) -> bool {
        matches!(self, Self::Private { .. } | Self::Ssh { .. })
    }

    /// Returns a compact status-bar badge describing the storage context.
    pub fn badge(&self) -> String {
        match self {
            Self::Profile { name } => name.clone(),
            Self::Private { .. } => "PRIVATE".to_string(),
            Self::Ssh { host, .. } => format!("ssh:{host}"),
        }
    }

    /// Returns the profile key used in SQLite tables when persistence is enabled.
    pub fn profile_id(&self) -> Option<&str> {
        match self {
            Self::Profile { name } => Some(name.as_str()),
            Self::Private { .. } | Self::Ssh { .. } => None,
        }
    }
}

// Legacy storage replaced unsupported characters with '_', so even a
// literal underscore may name a shared partition. Escape it, '~' and uppercase
// bytes as well so filenames remain distinct on case-insensitive volumes.
// A literal '.' can then separate components without occurring inside a token.
fn partition_token(raw: &str) -> String {
    use std::fmt::Write;

    let mut token = String::with_capacity(raw.len());
    for byte in raw.bytes() {
        match byte {
            b'a'..=b'z' | b'0'..=b'9' | b'-' => token.push(char::from(byte)),
            _ => write!(token, "~{byte:02x}").unwrap(),
        }
    }
    token
}

/// Lifecycle state of a `WebBuffer` independently of its live engine runtime.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum BufferLifecycle {
    Unloaded,
    Loading,
    Live,
    Suspended,
    Crashed { reason: String },
    Unloading,
    Closed,
}

/// Active modal input state for a window/pane.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InputMode {
    Normal,
    Insert,
    Passthrough,
    Prompt,
    Hint,
}

impl InputMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Normal => "NORMAL",
            Self::Insert => "INSERT",
            Self::Passthrough => "PASSTHROUGH",
            Self::Prompt => "PROMPT",
            Self::Hint => "HINT",
        }
    }
}

/// Built-in pure-Rust TUI buffer varieties.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InternalBufferKind {
    Buffers,
    HistoryTree,
    Help,
    Bindings,
    Downloads,
    Messages,
}

impl InternalBufferKind {
    pub fn title(self) -> &'static str {
        match self {
            Self::Buffers => "*Buffers*",
            Self::HistoryTree => "*History-Tree*",
            Self::Help => "*Help*",
            Self::Bindings => "*Bindings*",
            Self::Downloads => "*Downloads*",
            Self::Messages => "*Messages*",
        }
    }
}

/// Split orientation inside a binary `PaneTree`.
/// `Horizontal` splits side-by-side (`left | right`); `Vertical` splits stacked (`top / bottom`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SplitAxis {
    Horizontal,
    Vertical,
}

/// Cardinal direction for navigating between panes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    Left,
    Down,
    Up,
    Right,
}

/// Terminal grid rectangle in 0-based columns and rows.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CellRect {
    pub col: u16,
    pub row: u16,
    pub cols: u16,
    pub rows: u16,
}

/// Pixel-space rectangle.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PixelRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

/// Engine viewport size and scale factor.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ViewportSpec {
    pub width_px: u32,
    pub height_px: u32,
    pub dpr: f64,
}

/// Keyboard modifier flags.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Modifiers {
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
    pub meta: bool,
}

impl Modifiers {
    pub fn none() -> Self {
        Self::default()
    }

    pub fn any(self) -> bool {
        self.shift || self.ctrl || self.alt || self.meta
    }
}

/// Keyboard event phase.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KeyEventKind {
    Press,
    Repeat,
    Release,
}

/// Normalized key identifier.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(tag = "type", content = "value", rename_all = "snake_case")]
pub enum KeyCode {
    Char(char),
    Enter,
    Escape,
    Backspace,
    Tab,
    BackTab,
    Delete,
    Insert,
    Home,
    End,
    PageUp,
    PageDown,
    Left,
    Right,
    Up,
    Down,
    F(u8),
    Space,
}

/// Normalized key event produced by the Kitty keyboard parser.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyEvent {
    pub code: KeyCode,
    pub modifiers: Modifiers,
    pub kind: KeyEventKind,
    pub text: Option<String>,
}

/// Mouse button identifiers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MouseButton {
    Left,
    Middle,
    Right,
    WheelUp,
    WheelDown,
    WheelLeft,
    WheelRight,
    None,
}

/// Mouse event category.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MouseEventKind {
    Down,
    Up,
    Move,
    Drag,
    Wheel,
}

/// Pixel-coordinate mouse event parsed from SGR-Pixels (`1016`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct MouseEvent {
    pub kind: MouseEventKind,
    pub button: MouseButton,
    pub x_px: u32,
    pub y_px: u32,
    pub modifiers: Modifiers,
    pub delta_x: i32,
    pub delta_y: i32,
}

/// DOM hint metadata reported by the preload collector.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HintItem {
    pub hint_id: u32,
    pub code: String,
    pub text: String,
    pub url: String,
    pub tag: String,
    pub rect: PixelRect,
}

/// Heading metadata extracted from the active DOM for `jump-to-heading`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HeadingItem {
    pub level: u8,
    pub text: String,
    pub id: String,
    pub y_px: f64,
}

/// Electron `session.setProxy` configuration mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProxyMode {
    Direct,
    FixedServers,
    System,
}

/// Proxy configuration applied to an Electron session partition.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProxyConfig {
    pub mode: ProxyMode,
    pub proxy_rules: String,
    pub proxy_bypass_rules: String,
}
