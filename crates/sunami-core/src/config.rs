use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use globset::{Glob, GlobMatcher};
use serde::{Deserialize, Serialize};

use crate::keymap::KeymapScheme;
use crate::modes::CompiledAutoModeRule;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Config {
    pub general: GeneralConfig,
    pub keymap: KeymapConfig,
    pub hints: HintsConfig,
    pub mouse: MouseConfig,
    pub clipboard: ClipboardConfig,
    pub search_engines: SearchEnginesConfig,
    pub modes: ModesConfig,
    pub auto_mode: Vec<AutoModeRuleConfig>,
    pub profiles: BTreeMap<String, ProfileConfig>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct GeneralConfig {
    pub homepage: String,
    pub default_profile: String,
    pub restore_session: RestorePolicy,
    pub max_fps: u32,
    pub sleep_after_seconds: u64,
    pub open_popup_in_background: bool,
    pub confirm_delete_buffer: bool,
    pub user_agent: Option<String>,
    pub gpu_osr: bool,
}

impl Default for GeneralConfig {
    fn default() -> Self {
        Self {
            homepage: "about:blank".to_string(),
            default_profile: "default".to_string(),
            restore_session: RestorePolicy::Lazy,
            max_fps: 60,
            sleep_after_seconds: 900,
            open_popup_in_background: false,
            confirm_delete_buffer: true,
            user_agent: None,
            gpu_osr: true,
        }
    }
}

impl GeneralConfig {
    /// Returns the configured custom User-Agent if non-empty, or `None` to keep Electron's default.
    pub fn configured_user_agent(&self) -> Option<&str> {
        self.user_agent
            .as_deref()
            .map(str::trim)
            .filter(|ua| !ua.is_empty())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum RestorePolicy {
    #[default]
    Lazy,
    Eager,
    None,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct KeymapConfig {
    pub scheme: KeymapScheme,
    pub auto_insert_on_editable: bool,
    pub escape_blurs_input: bool,
    pub normal: BTreeMap<String, String>,
    pub insert: BTreeMap<String, String>,
    pub emacs: BTreeMap<String, String>,
}

impl Default for KeymapConfig {
    fn default() -> Self {
        Self {
            scheme: KeymapScheme::Vi,
            auto_insert_on_editable: true,
            escape_blurs_input: true,
            normal: BTreeMap::new(),
            insert: BTreeMap::new(),
            emacs: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct HintsConfig {
    pub characters: String,
    pub auto_follow: bool,
}

impl Default for HintsConfig {
    fn default() -> Self {
        Self {
            characters: "asdfjklgh".to_string(),
            auto_follow: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct MouseConfig {
    pub enabled_on_start: bool,
}

impl Default for MouseConfig {
    fn default() -> Self {
        Self { enabled_on_start: true }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct ClipboardConfig {
    pub osc52: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SearchEnginesConfig {
    pub default: String,
    #[serde(flatten)]
    pub engines: BTreeMap<String, String>,
}

impl Default for SearchEnginesConfig {
    fn default() -> Self {
        let mut engines = BTreeMap::new();
        engines.insert(
            "ddg".to_string(),
            "https://duckduckgo.com/?q={}".to_string(),
        );
        engines.insert(
            "gh".to_string(),
            "https://github.com/search?q={}".to_string(),
        );
        Self {
            default: "ddg".to_string(),
            engines,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ModesConfig {
    pub defaults: Vec<String>,
}

impl Default for ModesConfig {
    fn default() -> Self {
        Self {
            defaults: vec!["blocker-mode".to_string()],
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct AutoModeRuleConfig {
    #[serde(rename = "match")]
    pub pattern: String,
    pub regex: bool,
    pub enable: Vec<String>,
    pub disable: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct ProfileConfig {
    pub default_modes: Vec<String>,
    pub proxy: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UserScriptRunAt {
    DocumentStart,
    DocumentEnd,
}

#[derive(Debug, Clone)]
pub struct UserScript {
    pub name: String,
    pub path: PathBuf,
    pub matchers: Vec<GlobMatcher>,
    pub run_at: UserScriptRunAt,
    pub code: String,
}

impl UserScript {
    pub fn matches_url(&self, url: &str) -> bool {
        self.matchers.is_empty() || self.matchers.iter().any(|m| m.is_match(url))
    }
}

#[derive(Debug, Clone)]
pub struct UserStyle {
    pub name: String,
    pub path: PathBuf,
    pub css: String,
}

#[derive(Debug, Clone)]
pub struct LoadedConfigBundle {
    pub config: Config,
    pub auto_rules: Vec<CompiledAutoModeRule>,
    pub user_scripts: Vec<UserScript>,
    pub user_styles: Vec<UserStyle>,
}

impl Config {
    pub fn load_bundle(config_dir: &Path) -> Result<LoadedConfigBundle> {
        let cfg_path = config_dir.join("config.toml");
        let config = if cfg_path.exists() {
            let raw = fs::read_to_string(&cfg_path)
                .with_context(|| format!("failed to read {}", cfg_path.display()))?;
            toml::from_str(&raw)
                .with_context(|| format!("failed to parse {}", cfg_path.display()))?
        } else {
            Config::default()
        };

        let mut auto_rules = Vec::with_capacity(config.auto_mode.len());
        for rule in &config.auto_mode {
            let compiled = CompiledAutoModeRule::compile(
                &rule.pattern,
                rule.regex,
                rule.enable.clone(),
                rule.disable.clone(),
            )
            .map_err(|e| anyhow::anyhow!(e))?;
            auto_rules.push(compiled);
        }

        let user_scripts = load_user_scripts(&config_dir.join("scripts"))?;
        let user_styles = load_user_styles(&config_dir.join("styles"))?;

        Ok(LoadedConfigBundle {
            config,
            auto_rules,
            user_scripts,
            user_styles,
        })
    }

    /// Resolves raw user input into a navigable URL (direct URL, `localhost`, search alias, or fallback search).
    pub fn resolve_url_or_search(&self, raw: &str) -> String {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return self.general.homepage.clone();
        }
        if trimmed.contains("://")
            || trimmed.starts_with("about:")
            || trimmed.starts_with("file:")
            || trimmed.starts_with("data:")
        {
            return trimmed.to_string();
        }

        // Check search shortcut prefix (e.g. `gh ratatui`).
        if let Some((prefix, rest)) = trimmed.split_once(' ')
            && let Some(template) = self.search_engines.engines.get(prefix)
        {
            return template.replace("{}", &percent_encode_query(rest.trim()));
        }

        // Heuristic host detection: contains a dot without spaces or starts with localhost.
        if !trimmed.contains(' ')
            && (trimmed.starts_with("localhost")
                || trimmed.starts_with("127.0.0.1")
                || trimmed.contains('.'))
        {
            let scheme = if trimmed.starts_with("localhost") || trimmed.starts_with("127.0.0.1") {
                "http"
            } else {
                "https"
            };
            return format!("{scheme}://{trimmed}");
        }

        if let Some(template) = self
            .search_engines
            .engines
            .get(&self.search_engines.default)
        {
            return template.replace("{}", &percent_encode_query(trimmed));
        }

        format!("https://duckduckgo.com/?q={}", percent_encode_query(trimmed))
    }

    pub fn default_modes_for_profile(&self, profile: &str) -> Vec<String> {
        if let Some(p) = self.profiles.get(profile)
            && !p.default_modes.is_empty()
        {
            return p.default_modes.clone();
        }
        self.modes.defaults.clone()
    }
}

fn percent_encode_query(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            b' ' => out.push('+'),
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}

fn load_user_scripts(dir: &Path) -> Result<Vec<UserScript>> {
    if !dir.exists() {
        return Ok(Vec::new());
    }
    let mut scripts = Vec::new();
    let mut entries: Vec<_> = fs::read_dir(dir)?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.file_name().is_some_and(|n| n.to_string_lossy().ends_with(".user.js")))
        .collect();
    entries.sort();

    for path in entries {
        let code = fs::read_to_string(&path)?;
        let (matchers, run_at) = parse_userscript_headers(&code);
        let name = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string();
        scripts.push(UserScript {
            name,
            path,
            matchers,
            run_at,
            code,
        });
    }
    Ok(scripts)
}

fn parse_userscript_headers(code: &str) -> (Vec<GlobMatcher>, UserScriptRunAt) {
    let mut matchers = Vec::new();
    let mut run_at = UserScriptRunAt::DocumentEnd;
    let mut in_header = false;
    for line in code.lines() {
        let trimmed = line.trim();
        if trimmed.contains("==UserScript==") {
            in_header = true;
            continue;
        }
        if trimmed.contains("==/UserScript==") {
            break;
        }
        if !in_header {
            continue;
        }
        let body = trimmed.trim_start_matches("//").trim();
        if let Some(rest) = body.strip_prefix("@match").or_else(|| body.strip_prefix("@include")) {
            let pattern = rest.trim();
            if let Ok(glob) = Glob::new(pattern) {
                matchers.push(glob.compile_matcher());
            }
        } else if let Some(rest) = body.strip_prefix("@run-at") {
            if rest.trim() == "document-start" {
                run_at = UserScriptRunAt::DocumentStart;
            }
        }
    }
    (matchers, run_at)
}

fn load_user_styles(dir: &Path) -> Result<Vec<UserStyle>> {
    if !dir.exists() {
        return Ok(Vec::new());
    }
    let mut styles = Vec::new();
    let mut entries: Vec<_> = fs::read_dir(dir)?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|ext| ext == "css"))
        .collect();
    entries.sort();

    for path in entries {
        let css = fs::read_to_string(&path)?;
        let name = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string();
        styles.push(UserStyle { name, path, css });
    }
    Ok(styles)
}

#[cfg(test)]
mod tests {
    use super::Config;

    #[test]
    fn default_user_agent_is_none() {
        let cfg = Config::default();
        assert_eq!(cfg.general.user_agent, None);
        assert_eq!(cfg.general.configured_user_agent(), None);
    }

    #[test]
    fn custom_user_agent_trims_and_ignores_blank() {
        let custom: Config = toml::from_str("[general]\nuser_agent = \"  SunamiTest/1.0  \"\n").unwrap();
        assert_eq!(custom.general.configured_user_agent(), Some("SunamiTest/1.0"));

        let blank: Config = toml::from_str("[general]\nuser_agent = \"   \"\n").unwrap();
        assert_eq!(blank.general.configured_user_agent(), None);
    }

    #[test]
    fn legacy_clean_user_agent_field_is_ignored() {
        let legacy: Config = toml::from_str("[general]\nclean_user_agent = true\n").unwrap();
        assert_eq!(legacy.general.configured_user_agent(), None);
    }
}
