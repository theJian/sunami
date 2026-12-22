use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use sunami_proto::{InputMode, KeyCode, KeyEvent, Modifiers};

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct KeyStroke {
    pub code: KeyCode,
    pub modifiers: OrdModifiers,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct OrdModifiers {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub meta: bool,
}

impl From<Modifiers> for OrdModifiers {
    fn from(m: Modifiers) -> Self {
        Self {
            ctrl: m.ctrl,
            alt: m.alt,
            shift: m.shift,
            meta: m.meta,
        }
    }
}

impl KeyStroke {
    pub fn from_event(ev: &KeyEvent) -> Self {
        let mut mods = OrdModifiers::from(ev.modifiers);
        // Non-whitespace printable ASCII carries shift implicitly in Vi/Emacs notation (`H`, `G`, `?`, `:`, `+`).
        if let KeyCode::Char(c) = ev.code
            && c.is_ascii_graphic()
            && !mods.ctrl
            && !mods.alt
            && !mods.meta
        {
            mods.shift = false;
        }
        Self {
            code: ev.code.clone(),
            modifiers: mods,
        }
    }
}

/// Parses key sequence syntax (`"g g"`, `"C-w v"`, `"M-x"`, `"C-S-Esc"`, `"[ b"`).
pub fn parse_key_sequence(spec: &str) -> Result<Vec<KeyStroke>, String> {
    let mut strokes = Vec::new();
    for token in spec.split_whitespace() {
        strokes.push(parse_single_stroke(token)?);
    }
    if strokes.is_empty() {
        return Err("empty key sequence".to_string());
    }
    Ok(strokes)
}

fn parse_single_stroke(token: &str) -> Result<KeyStroke, String> {
    let mut mods = OrdModifiers::default();
    let parts: Vec<&str> = token.split('-').collect();
    let (mod_parts, key_part) = if parts.len() > 1 && !token.ends_with('-') {
        (&parts[..parts.len() - 1], parts[parts.len() - 1])
    } else if token == "-" {
        (&[][..], "-")
    } else {
        (&[][..], token)
    };

    for m in mod_parts {
        match *m {
            "C" | "Ctrl" => mods.ctrl = true,
            "M" | "Alt" | "A" => mods.alt = true,
            "S" | "Shift" => mods.shift = true,
            "Super" | "Cmd" | "D" => mods.meta = true,
            other => return Err(format!("unknown modifier '{other}' in '{token}'")),
        }
    }

    let code = match key_part {
        "Enter" | "Return" | "CR" => KeyCode::Enter,
        "Esc" | "Escape" => KeyCode::Escape,
        "Tab" => KeyCode::Tab,
        "BackTab" => KeyCode::BackTab,
        "Backspace" | "BS" => KeyCode::Backspace,
        "Delete" | "Del" => KeyCode::Delete,
        "Space" => KeyCode::Space,
        "Left" => KeyCode::Left,
        "Right" => KeyCode::Right,
        "Up" => KeyCode::Up,
        "Down" => KeyCode::Down,
        "Home" => KeyCode::Home,
        "End" => KeyCode::End,
        "PageUp" => KeyCode::PageUp,
        "PageDown" => KeyCode::PageDown,
        s if s.starts_with('F') && s.len() >= 2 && s[1..].chars().all(|c| c.is_ascii_digit()) => {
            let n: u8 = s[1..]
                .parse()
                .map_err(|_| format!("invalid function key '{s}'"))?;
            KeyCode::F(n)
        }
        s => {
            let mut chars = s.chars();
            let ch = chars
                .next()
                .ok_or_else(|| format!("empty key in '{token}'"))?;
            if chars.next().is_some() {
                return Err(format!("unknown key token '{token}'"));
            }
            if (mods.ctrl || mods.alt || mods.meta) && ch.is_ascii_uppercase() {
                mods.shift = true;
                KeyCode::Char(ch.to_ascii_lowercase())
            } else {
                KeyCode::Char(ch)
            }
        }
    };

    Ok(KeyStroke {
        code,
        modifiers: mods,
    })
}

pub fn format_key_sequence(strokes: &[KeyStroke]) -> String {
    strokes
        .iter()
        .map(format_single_stroke)
        .collect::<Vec<_>>()
        .join(" ")
}

fn format_single_stroke(s: &KeyStroke) -> String {
    let mut out = String::new();
    if s.modifiers.ctrl {
        out.push_str("C-");
    }
    if s.modifiers.alt {
        out.push_str("M-");
    }
    if s.modifiers.meta {
        out.push_str("Super-");
    }
    if s.modifiers.shift {
        out.push_str("S-");
    }
    match s.code {
        KeyCode::Char(c) => out.push(c),
        KeyCode::Enter => out.push_str("Enter"),
        KeyCode::Escape => out.push_str("Esc"),
        KeyCode::Backspace => out.push_str("Backspace"),
        KeyCode::Tab => out.push_str("Tab"),
        KeyCode::BackTab => out.push_str("BackTab"),
        KeyCode::Delete => out.push_str("Delete"),
        KeyCode::Insert => out.push_str("Insert"),
        KeyCode::Home => out.push_str("Home"),
        KeyCode::End => out.push_str("End"),
        KeyCode::PageUp => out.push_str("PageUp"),
        KeyCode::PageDown => out.push_str("PageDown"),
        KeyCode::Left => out.push_str("Left"),
        KeyCode::Right => out.push_str("Right"),
        KeyCode::Up => out.push_str("Up"),
        KeyCode::Down => out.push_str("Down"),
        KeyCode::F(n) => out.push_str(&format!("F{n}")),
        KeyCode::Space => out.push_str("Space"),
    }
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum KeymapScheme {
    #[default]
    Vi,
    Emacs,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolveResult {
    Exact(String),
    Prefix,
    Unbound,
}

#[derive(Debug, Clone, Default)]
pub struct Keymap {
    pub bindings: BTreeMap<Vec<KeyStroke>, String>,
}

impl Keymap {
    pub fn bind(&mut self, seq: &str, command: impl Into<String>) -> Result<(), String> {
        let parsed = parse_key_sequence(seq)?;
        self.bindings.insert(parsed, command.into());
        Ok(())
    }

    pub fn lookup(&self, chord: &[KeyStroke]) -> ResolveResult {
        if let Some(cmd) = self.bindings.get(chord) {
            return ResolveResult::Exact(cmd.clone());
        }
        if self
            .bindings
            .keys()
            .any(|k| k.len() > chord.len() && k.starts_with(chord))
        {
            ResolveResult::Prefix
        } else {
            ResolveResult::Unbound
        }
    }
}

/// Manages Vi, Emacs, and user-overridden keymaps with Nyxt precedence rules.
#[derive(Debug, Clone)]
pub struct KeymapManager {
    pub scheme: KeymapScheme,
    pub global: Keymap,
    pub vi_normal: Keymap,
    pub vi_insert: Keymap,
    pub passthrough: Keymap,
    pub internal: Keymap,
    pub emacs: Keymap,
}

impl Default for KeymapManager {
    fn default() -> Self {
        Self::new(KeymapScheme::Vi)
    }
}

impl KeymapManager {
    pub fn new(scheme: KeymapScheme) -> Self {
        let mut global = Keymap::default();
        for (k, cmd) in [
            ("C-w v", "split-vertical"),
            ("C-w s", "split-horizontal"),
            ("C-w h", "focus-pane-left"),
            ("C-w j", "focus-pane-down"),
            ("C-w k", "focus-pane-up"),
            ("C-w l", "focus-pane-right"),
            ("C-w q", "close-pane"),
            ("C-w o", "close-other-panes"),
            ("C-w =", "balance-panes"),
            ("F12", "toggle-devtools"),
            ("M-m", "toggle-mouse-mode"),
            ("M-x", "execute-command"),
        ] {
            let _ = global.bind(k, cmd);
        }

        const DELETE_BUFFER_KEY: &str = "D";
        let mut vi_normal = Keymap::default();
        for (k, cmd) in [
            ("j", "scroll-down"),
            ("k", "scroll-up"),
            ("h", "scroll-left"),
            ("l", "scroll-right"),
            ("C-d", "scroll-page-down"),
            ("C-u", "scroll-page-up"),
            ("g g", "scroll-to-top"),
            ("G", "scroll-to-bottom"),
            ("H", "history-backwards"),
            ("L", "history-forwards"),
            ("g H", "history-forwards-all-query"),
            ("g t", "history-tree"),
            ("r", "reload-current-buffer"),
            ("R", "reload-no-cache"),
            ("o", "set-url"),
            ("O", "set-url-new-buffer"),
            ("g o", "set-url-prefill"),
            ("f", "follow-hint"),
            ("F", "follow-hint-new-buffer"),
            ("y f", "copy-hint-url"),
            ("y y", "copy-selection"),
            ("y u", "copy-url"),
            ("y t", "copy-title"),
            ("p", "paste-url"),
            ("P", "paste-url-new-buffer"),
            ("/", "find-in-page"),
            ("?", "find-prev"),
            ("n", "next-match"),
            ("N", "prev-match"),
            ("g h", "jump-to-heading"),
            ("b", "switch-buffer"),
            ("B", "list-buffers"),
            (DELETE_BUFFER_KEY, "delete-current-buffer"),
            ("u", "reopen-last-buffer"),
            ("[ b", "previous-buffer"),
            ("] b", "next-buffer"),
            ("m", "set-bookmark"),
            ("g m", "open-bookmark"),
            ("i", "vi-insert-mode"),
            ("C-z", "passthrough-mode"),
            (":", "execute-command"),
            ("+", "zoom-in"),
            ("-", "zoom-out"),
            ("=", "zoom-reset"),
            ("g D", "toggle-devtools"),
            ("Z Z", "quit-client"),
            ("Z Q", "quit"),
        ] {
            let _ = vi_normal.bind(k, cmd);
        }

        let mut vi_insert = Keymap::default();
        let _ = vi_insert.bind("Esc", "vi-normal-mode");

        let mut passthrough = Keymap::default();
        let _ = passthrough.bind("C-S-Esc", "vi-normal-mode");
        let _ = passthrough.bind("M-Esc", "vi-normal-mode");

        let mut internal = Keymap::default();
        for (k, cmd) in [
            ("j", "internal-next-line"),
            ("k", "internal-prev-line"),
            ("Down", "internal-next-line"),
            ("Up", "internal-prev-line"),
            ("C-d", "internal-page-down"),
            ("C-u", "internal-page-up"),
            ("g g", "internal-top"),
            ("G", "internal-bottom"),
            ("Enter", "internal-activate"),
            (DELETE_BUFFER_KEY, "internal-delete"),
            ("x", "internal-cancel-download"),
            ("r", "internal-retry-download"),
            ("s", "internal-toggle-suspend"),
            ("y", "internal-yank"),
            ("q", "delete-current-buffer"),
        ] {
            let _ = internal.bind(k, cmd);
        }

        let mut emacs = Keymap::default();
        for (k, cmd) in [
            ("C-l", "set-url"),
            ("M-l", "set-url-new-buffer"),
            ("C-x b", "switch-buffer"),
            ("C-x C-b", "list-buffers"),
            ("C-x k", "delete-current-buffer"),
            ("C-x 2", "split-horizontal"),
            ("C-x 3", "split-vertical"),
            ("C-x 0", "close-pane"),
            ("C-x 1", "close-other-panes"),
            ("C-x o", "focus-next-pane"),
            ("C-g", "follow-hint"),
            ("M-g", "follow-hint-new-buffer"),
            ("C-s", "find-in-page"),
            ("C-r", "find-prev"),
            ("C-n", "scroll-down"),
            ("C-p", "scroll-up"),
            ("M-<", "scroll-to-top"),
            ("M->", "scroll-to-bottom"),
            ("C-b", "history-backwards"),
            ("C-f", "history-forwards"),
            ("C-z", "passthrough-mode"),
            ("C-x C-c", "quit"),
        ] {
            let _ = emacs.bind(k, cmd);
        }

        Self {
            scheme,
            global,
            vi_normal,
            vi_insert,
            passthrough,
            internal,
            emacs,
        }
    }

    pub fn apply_overrides(
        &mut self,
        normal_overrides: &BTreeMap<String, String>,
        insert_overrides: &BTreeMap<String, String>,
        emacs_overrides: &BTreeMap<String, String>,
    ) -> Result<(), String> {
        for (k, cmd) in normal_overrides {
            self.vi_normal.bind(k, cmd)?;
        }
        for (k, cmd) in insert_overrides {
            self.vi_insert.bind(k, cmd)?;
        }
        for (k, cmd) in emacs_overrides {
            self.emacs.bind(k, cmd)?;
        }
        Ok(())
    }

    /// Resolves `chord` according to precedence:
    /// Passthrough > Insert > InternalBuffer > Active Mode (Vi Normal / Emacs) > Global.
    pub fn resolve(
        &self,
        input_mode: InputMode,
        is_internal: bool,
        chord: &[KeyStroke],
    ) -> ResolveResult {
        if input_mode == InputMode::Passthrough {
            return self.passthrough.lookup(chord);
        }
        if input_mode == InputMode::Insert {
            return self.vi_insert.lookup(chord);
        }
        let mut any_prefix = false;
        if is_internal {
            match self.internal.lookup(chord) {
                r @ ResolveResult::Exact(_) => return r,
                ResolveResult::Prefix => any_prefix = true,
                ResolveResult::Unbound => {}
            }
        }
        let scheme_map = match self.scheme {
            KeymapScheme::Vi => &self.vi_normal,
            KeymapScheme::Emacs => &self.emacs,
        };
        match scheme_map.lookup(chord) {
            r @ ResolveResult::Exact(_) => return r,
            ResolveResult::Prefix => any_prefix = true,
            ResolveResult::Unbound => {}
        }
        match self.global.lookup(chord) {
            r @ ResolveResult::Exact(_) => r,
            ResolveResult::Prefix => ResolveResult::Prefix,
            ResolveResult::Unbound => {
                if any_prefix {
                    ResolveResult::Prefix
                } else {
                    ResolveResult::Unbound
                }
            }
        }
    }

    /// Returns a formatted flat table for `*Bindings*`.
    pub fn describe_rows(&self) -> Vec<(String, String, String)> {
        let mut rows = Vec::new();
        let active_name = match self.scheme {
            KeymapScheme::Vi => "vi-normal",
            KeymapScheme::Emacs => "emacs",
        };
        let active_map = match self.scheme {
            KeymapScheme::Vi => &self.vi_normal,
            KeymapScheme::Emacs => &self.emacs,
        };
        for (scope, map) in [
            (active_name, active_map),
            ("global", &self.global),
            ("vi-insert", &self.vi_insert),
            ("passthrough", &self.passthrough),
            ("internal-buffer", &self.internal),
        ] {
            for (seq, cmd) in &map.bindings {
                rows.push((format_key_sequence(seq), cmd.clone(), scope.to_string()));
            }
        }
        rows
    }
}
