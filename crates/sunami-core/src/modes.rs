use std::collections::BTreeMap;

use globset::{Glob, GlobMatcher};
use regex::Regex;
use sunami_proto::BufferId;

pub const DEFAULT_DARK_MODE_CSS: &str = r#"
html {
    filter: invert(90%) hue-rotate(180deg) !important;
    background: #141414 !important;
}
img, video, picture, canvas, svg, [style*="background-image"] {
    filter: invert(100%) hue-rotate(180deg) !important;
}
"#;

#[derive(Debug, Clone)]
pub struct ModeSpec {
    pub name: &'static str,
    pub doc: &'static str,
    pub badge: &'static str,
}

/// Registry of all V1 modes.
#[derive(Debug, Clone)]
pub struct ModeRegistry {
    modes: BTreeMap<&'static str, ModeSpec>,
}

impl Default for ModeRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl ModeRegistry {
    pub fn new() -> Self {
        let list = [
            ModeSpec { name: "vi-normal-mode", doc: "Vi modal navigation and command bindings.", badge: "vi" },
            ModeSpec { name: "vi-insert-mode", doc: "Forwards keystrokes to focused page elements.", badge: "ins" },
            ModeSpec { name: "passthrough-mode", doc: "Bypasses all bindings except C-S-Esc / M-Esc.", badge: "pass" },
            ModeSpec { name: "hint-mode", doc: "DOM link hints synchronized with Prompt Buffer.", badge: "hint" },
            ModeSpec { name: "blocker-mode", doc: "Blocks ad/tracker requests and cosmetic page elements.", badge: "blk" },
            ModeSpec { name: "dark-mode", doc: "Applies high-contrast dark mode stylesheet.", badge: "drk" },
            ModeSpec { name: "no-script-mode", doc: "Blocks script requests and injects script-src 'none' CSP.", badge: "ns" },
            ModeSpec { name: "reader-mode", doc: "Extracts main article text into a clean offline view.", badge: "rdr" },
            ModeSpec { name: "auto-mode", doc: "Applies mode enable/disable rules automatically by URL.", badge: "auto" },
        ];
        let mut modes = BTreeMap::new();
        for m in list {
            modes.insert(m.name, m);
        }
        Self { modes }
    }

    pub fn get(&self, name: &str) -> Option<&ModeSpec> {
        self.modes.get(name)
    }

    pub fn can_toggle(name: &str) -> bool {
        matches!(name, "blocker-mode" | "no-script-mode" | "reader-mode" | "dark-mode")
    }

    pub fn badge_list(&self, active_modes: &[String]) -> Vec<String> {
        active_modes
            .iter()
            .filter_map(|m| self.modes.get(m.as_str()).map(|s| s.badge.to_string()))
            .collect()
    }
}

/// Lifecycle hooks emitted by `sunami-core` (extensible hook seam for future scripting).
#[derive(Debug, Clone)]
pub enum HookEvent {
    BufferCreated { buffer_id: BufferId },
    NavigationCommitted { buffer_id: BufferId, url: String },
    ModeToggled { buffer_id: BufferId, mode: String, enabled: bool },
}

pub type HookCallback = Box<dyn Fn(&HookEvent) + Send + Sync>;

#[derive(Default)]
pub struct HookBus {
    listeners: Vec<HookCallback>,
}

impl HookBus {
    pub fn subscribe(&mut self, cb: HookCallback) {
        self.listeners.push(cb);
    }

    pub fn emit(&self, event: &HookEvent) {
        for cb in &self.listeners {
            cb(event);
        }
    }
}

/// Compiled `[[auto_mode]]` rule from `config.toml`.
#[derive(Debug, Clone)]
pub struct CompiledAutoModeRule {
    pub pattern: String,
    matcher: PatternKind,
    pub enable: Vec<String>,
    pub disable: Vec<String>,
}

#[derive(Debug, Clone)]
enum PatternKind {
    Glob(GlobMatcher),
    Regex(Regex),
}

impl CompiledAutoModeRule {
    pub fn compile(
        pattern: &str,
        is_regex: bool,
        enable: Vec<String>,
        disable: Vec<String>,
    ) -> Result<Self, String> {
        let matcher = if is_regex {
            PatternKind::Regex(
                Regex::new(pattern).map_err(|e| format!("invalid auto_mode regex '{pattern}': {e}"))?,
            )
        } else {
            PatternKind::Glob(
                Glob::new(pattern)
                    .map_err(|e| format!("invalid auto_mode glob '{pattern}': {e}"))?
                    .compile_matcher(),
            )
        };
        Ok(Self {
            pattern: pattern.to_string(),
            matcher,
            enable,
            disable,
        })
    }

    pub fn matches(&self, url: &str) -> bool {
        match &self.matcher {
            PatternKind::Glob(g) => g.is_match(url),
            PatternKind::Regex(r) => r.is_match(url),
        }
    }
}

/// Evaluates `auto-mode` URL rules to produce effective mode sets per navigation.
#[derive(Debug, Clone, Default)]
pub struct AutoModeMatcher {
    rules: Vec<CompiledAutoModeRule>,
}

impl AutoModeMatcher {
    pub fn new(rules: Vec<CompiledAutoModeRule>) -> Self {
        Self { rules }
    }

    /// Computes `(to_enable, to_disable)` diffs aggregated across rules matching `url`.
    pub fn matching_diffs(&self, url: &str) -> (Vec<String>, Vec<String>) {
        let mut to_enable: Vec<String> = Vec::new();
        let mut to_disable: Vec<String> = Vec::new();
        for rule in &self.rules {
            if rule.matches(url) {
                for m in &rule.enable {
                    to_disable.retain(|x| x != m);
                    if !to_enable.contains(m) {
                        to_enable.push(m.clone());
                    }
                }
                for m in &rule.disable {
                    to_enable.retain(|x| x != m);
                    if !to_disable.contains(m) {
                        to_disable.push(m.clone());
                    }
                }
            }
        }
        (to_enable, to_disable)
    }

    /// Computes `(to_enable, to_disable)` relative to `default_modes` for a committed URL.
    pub fn evaluate(&self, url: &str, default_modes: &[String]) -> (Vec<String>, Vec<String>) {
        let mut desired: Vec<String> = default_modes.to_vec();
        for rule in &self.rules {
            if rule.matches(url) {
                for m in &rule.enable {
                    if !desired.contains(m) {
                        desired.push(m.clone());
                    }
                }
                for m in &rule.disable {
                    desired.retain(|existing| existing != m);
                }
            }
        }
        let disabled: Vec<String> = default_modes
            .iter()
            .filter(|m| !desired.contains(m))
            .cloned()
            .collect();
        (desired, disabled)
    }
}
