use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use anyhow::Result;
use async_trait::async_trait;
use crate::config::{UserScript, UserScriptRunAt};
use crate::modes::AutoModeMatcher;
use sunami_proto::{
    BufferId, DevToolsTarget, InspectorSpec, EngineInputEvent, HeadingItem, HintItem, ProxyConfig, ReaderContent,
    RuntimeGen, SleepReadiness, ViewportSpec,
};

/// Shared by the coordinator and the engine IPC task so both use the same
/// Rust regex/glob semantics, even during redirects or page-initiated loads.
#[derive(Debug, Default)]
pub struct DocumentRules {
    pub modes: AutoModeMatcher,
    pub scripts: Vec<UserScript>,
}

impl DocumentRules {
    pub fn policy_for(&self, url: &str) -> sunami_proto::DocumentPolicy {
        let (enable, disable) = self.modes.matching_diffs(url);
        let override_for = |name: &str| {
            if enable.iter().any(|m| m == name) {
                Some(true)
            } else if disable.iter().any(|m| m == name) {
                Some(false)
            } else {
                None
            }
        };
        let mut policy = sunami_proto::DocumentPolicy {
            blocker: override_for("blocker-mode"),
            no_script: override_for("no-script-mode"),
            ..Default::default()
        };
        for script in self.scripts.iter().filter(|s| s.matches_url(url)) {
            match script.run_at {
                UserScriptRunAt::DocumentStart => policy.start_scripts.push(script.code.clone()),
                UserScriptRunAt::DocumentEnd => policy.end_scripts.push(script.code.clone()),
            }
        }
        policy
    }
}

#[derive(Debug, Clone)]
pub struct CreateRuntimeParams {
    pub buffer_id: BufferId,
    pub runtime_gen: RuntimeGen,
    pub partition: String,
    pub permission_profile: Option<String>,
    pub allowed_permissions: Vec<(String, String, String)>,
    pub url: String,
    pub viewport: ViewportSpec,
    pub user_agent: Option<String>,
    pub gpu_osr: bool,
    pub max_fps: u32,
    pub blocker_enabled: bool,
    pub no_script_enabled: bool,
    pub allow_partial: bool,
}

#[derive(Debug, Clone)]
pub struct FindQuery {
    pub text: String,
    pub forward: bool,
    pub match_case: bool,
    pub find_next: bool,
    pub stop: bool,
}

/// Engine-agnostic boundary keeping Sunami's Nyxt core decoupled from Electron/CEF.
#[async_trait]
pub trait EngineAdapter: Send + Sync {
    fn set_document_rules(&self, rules: Arc<DocumentRules>);
    async fn create_runtime(&self, req: CreateRuntimeParams) -> Result<()>;
    async fn destroy_runtime(
        &self,
        id: BufferId,
        runtime_gen: RuntimeGen,
    ) -> Result<()>;
    async fn control_download(&self, action: sunami_proto::DownloadAction) -> Result<()>;
    async fn adopt_popup(&self, popup_id: u64, buffer_id: Option<BufferId>, runtime_gen: RuntimeGen) -> Result<()>;
    async fn release_partition(&self, partition: &str) -> Result<()>;
    async fn navigate(&self, id: BufferId, runtime_gen: RuntimeGen, url: &str) -> Result<()>;
    async fn history_step(&self, id: BufferId, runtime_gen: RuntimeGen, delta: i32) -> Result<()>;
    async fn reload(
        &self,
        id: BufferId,
        runtime_gen: RuntimeGen,
        ignore_cache: bool,
    ) -> Result<()>;
    async fn request_full_frame(&self, buffer_id: BufferId, runtime_gen: RuntimeGen) -> Result<()>;
    async fn resize_viewport(
        &self,
        id: BufferId,
        runtime_gen: RuntimeGen,
        vp: ViewportSpec,
    ) -> Result<()>;
    async fn set_painting(
        &self,
        id: BufferId,
        runtime_gen: RuntimeGen,
        enabled: bool,
        allow_partial: bool,
    ) -> Result<()>;
    async fn send_input(
        &self,
        id: BufferId,
        runtime_gen: RuntimeGen,
        input: EngineInputEvent,
    ) -> Result<()>;
    async fn insert_text(&self, id: BufferId, runtime_gen: RuntimeGen, text: &str) -> Result<()>;
    async fn query_hints(
        &self,
        id: BufferId,
        runtime_gen: RuntimeGen,
        chars: &str,
    ) -> Result<Vec<HintItem>>;
    async fn filter_hints(
        &self,
        id: BufferId,
        runtime_gen: RuntimeGen,
        matching_hint_ids: Vec<u32>,
    ) -> Result<()>;
    async fn clear_hints(&self, id: BufferId, runtime_gen: RuntimeGen) -> Result<()>;
    async fn click_hint(
        &self,
        id: BufferId,
        runtime_gen: RuntimeGen,
        hint_id: u32,
        new_tab: bool,
    ) -> Result<()>;
    async fn query_headings(
        &self,
        id: BufferId,
        runtime_gen: RuntimeGen,
    ) -> Result<Vec<HeadingItem>>;
    async fn query_selection(
        &self,
        id: BufferId,
        runtime_gen: RuntimeGen,
    ) -> Result<String>;
    async fn scroll_to_y(&self, id: BufferId, runtime_gen: RuntimeGen, y_px: f64) -> Result<()>;
    async fn scroll_by(
        &self,
        id: BufferId,
        runtime_gen: RuntimeGen,
        dx: f64,
        dy: f64,
    ) -> Result<()>;
    async fn extract_reader(&self, id: BufferId, runtime_gen: RuntimeGen) -> Result<ReaderContent>;
    async fn set_zoom(&self, id: BufferId, runtime_gen: RuntimeGen, factor: f64) -> Result<()>;
    async fn find_in_page(
        &self,
        id: BufferId,
        runtime_gen: RuntimeGen,
        query: FindQuery,
    ) -> Result<()>;
    async fn execute_script(
        &self,
        id: BufferId,
        runtime_gen: RuntimeGen,
        js: &str,
    ) -> Result<serde_json::Value>;
    async fn insert_css(&self, id: BufferId, runtime_gen: RuntimeGen, css: &str) -> Result<String>;
    async fn remove_css(&self, id: BufferId, runtime_gen: RuntimeGen, css_key: &str) -> Result<()>;
    async fn set_partition_proxy(&self, partition: &str, config: ProxyConfig) -> Result<()>;
    async fn set_no_script(&self, id: BufferId, runtime_gen: RuntimeGen, enabled: bool) -> Result<()>;
    async fn update_blocker_rules(&self, rules: Vec<String>) -> Result<()>;
    async fn set_blocker_enabled(&self, buffer_id: BufferId, runtime_gen: RuntimeGen, enabled: bool) -> Result<()>;
    async fn respond_permission(&self, req_id: u64, allow: bool, remember: bool) -> Result<()>;
    async fn respond_dialog(
        &self,
        req_id: u64,
        accept: bool,
        prompt_text: Option<String>,
    ) -> Result<()>;
    async fn respond_file_chooser(&self, req_id: u64, files: Vec<PathBuf>) -> Result<()>;
    async fn set_devtools_theme(&self, buffer_id: BufferId, runtime_gen: RuntimeGen, dark: bool) -> Result<()>;
    async fn create_devtools(&self, inspector: InspectorSpec) -> Result<()>;
    async fn list_devtools_targets(&self) -> Result<Vec<DevToolsTarget>>;
    async fn query_sleep_readiness(
        &self,
        id: BufferId,
        runtime_gen: RuntimeGen,
    ) -> Result<SleepReadiness>;
    fn is_alive(&self) -> bool;
    fn worker_pid(&self) -> Option<u32>;
}

#[derive(Debug, Clone, PartialEq)]
pub enum MockCall {
    CreateDevTools(InspectorSpec),
    SetDevToolsTheme { buffer_id: BufferId, runtime_gen: RuntimeGen, dark: bool },
    ControlDownload(sunami_proto::DownloadAction),
    ReleasePartition(String),
    CreateRuntime {
        buffer_id: BufferId,
        runtime_gen: RuntimeGen,
        partition: String,
        url: String,
    },
    DestroyRuntime {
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
    ResizeViewport {
        buffer_id: BufferId,
        runtime_gen: RuntimeGen,
        width_px: u32,
        height_px: u32,
    },
    SetPainting {
        buffer_id: BufferId,
        runtime_gen: RuntimeGen,
        enabled: bool,
        allow_partial: bool,
    },
    SendInput {
        buffer_id: BufferId,
        runtime_gen: RuntimeGen,
    },
    InsertText {
        buffer_id: BufferId,
        runtime_gen: RuntimeGen,
        text: String,
    },
    QueryHints {
        buffer_id: BufferId,
        runtime_gen: RuntimeGen,
    },
    ClickHint {
        buffer_id: BufferId,
        runtime_gen: RuntimeGen,
        hint_id: u32,
        new_tab: bool,
    },
    ClearHints {
        buffer_id: BufferId,
        runtime_gen: RuntimeGen,
    },
    ScrollBy {
        buffer_id: BufferId,
        dx: f64,
        dy: f64,
    },
    InsertCss {
        buffer_id: BufferId,
        css_key: String,
    },
    RemoveCss {
        buffer_id: BufferId,
        css_key: String,
    },
    SetPartitionProxy {
        partition: String,
        proxy_rules: String,
    },
    SetNoScript {
        buffer_id: BufferId,
        enabled: bool,
    },
    SetBlockerEnabled {
        buffer_id: BufferId,
        runtime_gen: RuntimeGen,
        enabled: bool,
    },
    RespondPermission {
        req_id: u64,
        allow: bool,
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
}

#[derive(Debug, Default)]
pub struct MockEngineState {
    pub document_rules: Arc<DocumentRules>,
    pub calls: Vec<MockCall>,
    pub hints: HashMap<BufferId, Vec<HintItem>>,
    pub headings: HashMap<BufferId, Vec<HeadingItem>>,
    pub selections: HashMap<BufferId, String>,
    pub sleep_readiness: HashMap<BufferId, SleepReadiness>,
    pub devtools_targets: Vec<DevToolsTarget>,
    pub css_counter: u64,
}

/// Deterministic in-memory engine adapter for unit and daemon tests.
#[derive(Debug, Clone, Default)]
pub struct MockEngineAdapter {
    pub state: Arc<Mutex<MockEngineState>>,
}

impl MockEngineAdapter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn calls(&self) -> Vec<MockCall> {
        self.state.lock().unwrap().calls.clone()
    }

    pub fn clear_calls(&self) {
        self.state.lock().unwrap().calls.clear();
    }

    pub fn set_hints(&self, id: BufferId, hints: Vec<HintItem>) {
        self.state.lock().unwrap().hints.insert(id, hints);
    }

    pub fn set_selection(&self, id: BufferId, text: impl Into<String>) {
        self.state
            .lock()
            .unwrap()
            .selections
            .insert(id, text.into());
    }

    pub fn set_sleep_readiness(&self, id: BufferId, readiness: SleepReadiness) {
        self.state.lock().unwrap().sleep_readiness.insert(id, readiness);
    }
}

#[async_trait]
impl EngineAdapter for MockEngineAdapter {
    fn set_document_rules(&self, rules: Arc<DocumentRules>) {
        self.state.lock().unwrap().document_rules = rules;
    }

    async fn create_runtime(&self, req: CreateRuntimeParams) -> Result<()> {
        self.state.lock().unwrap().calls.push(MockCall::CreateRuntime {
            buffer_id: req.buffer_id,
            runtime_gen: req.runtime_gen,
            partition: req.partition,
            url: req.url,
        });
        Ok(())
    }

    async fn destroy_runtime(
        &self,
        id: BufferId,
        runtime_gen: RuntimeGen,
    ) -> Result<()> {
        self.state.lock().unwrap().calls.push(MockCall::DestroyRuntime {
            buffer_id: id,
            runtime_gen,
        });
        Ok(())
    }

    async fn control_download(&self, action: sunami_proto::DownloadAction) -> Result<()> {
        self.state.lock().unwrap().calls.push(MockCall::ControlDownload(action));
        Ok(())
    }
    async fn adopt_popup(&self, _popup_id: u64, _buffer_id: Option<BufferId>, _runtime_gen: RuntimeGen) -> Result<()> { Ok(()) }

    async fn release_partition(&self, partition: &str) -> Result<()> {
        self.state.lock().unwrap().calls.push(MockCall::ReleasePartition(partition.to_owned()));
        Ok(())
    }

    async fn navigate(&self, id: BufferId, runtime_gen: RuntimeGen, url: &str) -> Result<()> {
        self.state.lock().unwrap().calls.push(MockCall::Navigate {
            buffer_id: id,
            runtime_gen,
            url: url.to_string(),
        });
        Ok(())
    }

    async fn history_step(&self, id: BufferId, runtime_gen: RuntimeGen, delta: i32) -> Result<()> {
        self.state.lock().unwrap().calls.push(MockCall::HistoryStep {
            buffer_id: id,
            runtime_gen,
            delta,
        });
        Ok(())
    }

    async fn reload(
        &self,
        id: BufferId,
        runtime_gen: RuntimeGen,
        ignore_cache: bool,
    ) -> Result<()> {
        self.state.lock().unwrap().calls.push(MockCall::Reload {
            buffer_id: id,
            runtime_gen,
            ignore_cache,
        });
        Ok(())
    }

    async fn request_full_frame(&self, buffer_id: BufferId, runtime_gen: RuntimeGen) -> Result<()> {
        self.state.lock().unwrap().calls.push(MockCall::RequestFullFrame { buffer_id, runtime_gen });
        Ok(())
    }

    async fn resize_viewport(
        &self,
        id: BufferId,
        runtime_gen: RuntimeGen,
        vp: ViewportSpec,
    ) -> Result<()> {
        self.state.lock().unwrap().calls.push(MockCall::ResizeViewport {
            buffer_id: id,
            runtime_gen,
            width_px: vp.width_px,
            height_px: vp.height_px,
        });
        Ok(())
    }

    async fn set_painting(
        &self,
        id: BufferId,
        runtime_gen: RuntimeGen,
        enabled: bool,
        allow_partial: bool,
    ) -> Result<()> {
        self.state.lock().unwrap().calls.push(MockCall::SetPainting {
            buffer_id: id,
            runtime_gen,
            enabled,
            allow_partial,
        });
        Ok(())
    }

    async fn send_input(
        &self,
        id: BufferId,
        runtime_gen: RuntimeGen,
        _input: EngineInputEvent,
    ) -> Result<()> {
        self.state.lock().unwrap().calls.push(MockCall::SendInput {
            buffer_id: id,
            runtime_gen,
        });
        Ok(())
    }

    async fn insert_text(&self, id: BufferId, runtime_gen: RuntimeGen, text: &str) -> Result<()> {
        self.state.lock().unwrap().calls.push(MockCall::InsertText {
            buffer_id: id,
            runtime_gen,
            text: text.to_string(),
        });
        Ok(())
    }

    async fn query_hints(
        &self,
        id: BufferId,
        runtime_gen: RuntimeGen,
        _chars: &str,
    ) -> Result<Vec<HintItem>> {
        let mut st = self.state.lock().unwrap();
        st.calls.push(MockCall::QueryHints {
            buffer_id: id,
            runtime_gen,
        });
        Ok(st.hints.get(&id).cloned().unwrap_or_default())
    }

    async fn filter_hints(
        &self,
        _id: BufferId,
        _runtime_gen: RuntimeGen,
        _matching_hint_ids: Vec<u32>,
    ) -> Result<()> {
        Ok(())
    }

    async fn clear_hints(&self, id: BufferId, runtime_gen: RuntimeGen) -> Result<()> {
        self.state.lock().unwrap().calls.push(MockCall::ClearHints {
            buffer_id: id,
            runtime_gen,
        });
        Ok(())
    }

    async fn click_hint(
        &self,
        id: BufferId,
        runtime_gen: RuntimeGen,
        hint_id: u32,
        new_tab: bool,
    ) -> Result<()> {
        self.state.lock().unwrap().calls.push(MockCall::ClickHint {
            buffer_id: id,
            runtime_gen,
            hint_id,
            new_tab,
        });
        Ok(())
    }

    async fn query_headings(
        &self,
        id: BufferId,
        _runtime_gen: RuntimeGen,
    ) -> Result<Vec<HeadingItem>> {
        Ok(self
            .state
            .lock()
            .unwrap()
            .headings
            .get(&id)
            .cloned()
            .unwrap_or_default())
    }

    async fn query_selection(
        &self,
        id: BufferId,
        _runtime_gen: RuntimeGen,
    ) -> Result<String> {
        Ok(self
            .state
            .lock()
            .unwrap()
            .selections
            .get(&id)
            .cloned()
            .unwrap_or_default())
    }

    async fn scroll_to_y(&self, _id: BufferId, _runtime_gen: RuntimeGen, _y_px: f64) -> Result<()> {
        Ok(())
    }

    async fn scroll_by(
        &self,
        id: BufferId,
        _runtime_gen: RuntimeGen,
        dx: f64,
        dy: f64,
    ) -> Result<()> {
        self.state.lock().unwrap().calls.push(MockCall::ScrollBy {
            buffer_id: id,
            dx,
            dy,
        });
        Ok(())
    }

    async fn extract_reader(
        &self,
        _id: BufferId,
        _runtime_gen: RuntimeGen,
    ) -> Result<ReaderContent> {
        Ok(ReaderContent {
            title: "Mock Article".to_string(),
            byline: "Mock Author".to_string(),
            html: "<article><h1>Mock Article</h1><p>Content</p></article>".to_string(),
        })
    }

    async fn set_zoom(&self, _id: BufferId, _runtime_gen: RuntimeGen, _factor: f64) -> Result<()> {
        Ok(())
    }

    async fn find_in_page(
        &self,
        _id: BufferId,
        _runtime_gen: RuntimeGen,
        _query: FindQuery,
    ) -> Result<()> {
        Ok(())
    }

    async fn execute_script(
        &self,
        _id: BufferId,
        _runtime_gen: RuntimeGen,
        _js: &str,
    ) -> Result<serde_json::Value> {
        Ok(serde_json::Value::Null)
    }

    async fn insert_css(&self, id: BufferId, _runtime_gen: RuntimeGen, _css: &str) -> Result<String> {
        let mut st = self.state.lock().unwrap();
        st.css_counter += 1;
        let key = format!("css_{}", st.css_counter);
        st.calls.push(MockCall::InsertCss {
            buffer_id: id,
            css_key: key.clone(),
        });
        Ok(key)
    }

    async fn remove_css(&self, id: BufferId, _runtime_gen: RuntimeGen, css_key: &str) -> Result<()> {
        self.state.lock().unwrap().calls.push(MockCall::RemoveCss {
            buffer_id: id,
            css_key: css_key.to_string(),
        });
        Ok(())
    }

    async fn set_partition_proxy(&self, partition: &str, config: ProxyConfig) -> Result<()> {
        self.state.lock().unwrap().calls.push(MockCall::SetPartitionProxy {
            partition: partition.to_string(),
            proxy_rules: config.proxy_rules,
        });
        Ok(())
    }

    async fn set_no_script(&self, id: BufferId, _runtime_gen: RuntimeGen, enabled: bool) -> Result<()> {
        self.state.lock().unwrap().calls.push(MockCall::SetNoScript {
            buffer_id: id,
            enabled,
        });
        Ok(())
    }

    async fn update_blocker_rules(&self, _rules: Vec<String>) -> Result<()> {
        Ok(())
    }

    async fn set_blocker_enabled(&self, buffer_id: BufferId, runtime_gen: RuntimeGen, enabled: bool) -> Result<()> {
        self.state.lock().unwrap().calls.push(MockCall::SetBlockerEnabled {
            buffer_id,
            runtime_gen,
            enabled,
        });
        Ok(())
    }

    async fn respond_permission(&self, req_id: u64, allow: bool, _remember: bool) -> Result<()> {
        self.state
            .lock()
            .unwrap()
            .calls
            .push(MockCall::RespondPermission { req_id, allow });
        Ok(())
    }

    async fn respond_dialog(
        &self,
        req_id: u64,
        accept: bool,
        prompt_text: Option<String>,
    ) -> Result<()> {
        self.state.lock().unwrap().calls.push(MockCall::RespondDialog {
            req_id,
            accept,
            prompt_text,
        });
        Ok(())
    }

    async fn respond_file_chooser(&self, req_id: u64, files: Vec<PathBuf>) -> Result<()> {
        self.state
            .lock()
            .unwrap()
            .calls
            .push(MockCall::RespondFileChooser { req_id, files });
        Ok(())
    }

    async fn set_devtools_theme(&self, buffer_id: BufferId, runtime_gen: RuntimeGen, dark: bool) -> Result<()> {
        self.state.lock().unwrap().calls.push(MockCall::SetDevToolsTheme { buffer_id, runtime_gen, dark });
        Ok(())
    }

    async fn create_devtools(&self, inspector: InspectorSpec) -> Result<()> {
        let mut state = self.state.lock().unwrap();
        state.calls.push(MockCall::CreateDevTools(inspector));
        anyhow::ensure!(
            state.devtools_targets.iter().any(|t| t.buffer_id == inspector.target_id
                && t.runtime_gen == inspector.target_gen),
            "No DevTools target available"
        );
        Ok(())
    }

    async fn list_devtools_targets(&self) -> Result<Vec<DevToolsTarget>> {
        Ok(self.state.lock().unwrap().devtools_targets.clone())
    }

    async fn query_sleep_readiness(
        &self,
        id: BufferId,
        _gen: RuntimeGen,
    ) -> Result<SleepReadiness> {
        Ok(self
            .state
            .lock()
            .unwrap()
            .sleep_readiness
            .get(&id)
            .cloned()
            .unwrap_or(SleepReadiness {
                safe_to_sleep: true,
                audible: false,
                media_capture: false,
                dirty_form: false,
            }))
    }

    fn is_alive(&self) -> bool {
        true
    }

    fn worker_pid(&self) -> Option<u32> {
        Some(99999)
    }
}

#[tokio::test]
async fn mock_rejects_missing_inspector_target() {
    let engine = MockEngineAdapter::new();
    let inspector = InspectorSpec {
        buffer_id: BufferId(30),
        runtime_gen: RuntimeGen(2),
        target_id: BufferId(5),
        target_gen: RuntimeGen(1),
        viewport: ViewportSpec { width_px: 800, height_px: 600, dpr: 2.0 },
        gpu_osr: true,
        max_fps: 60,
    };
    assert!(engine.create_devtools(inspector).await.is_err());
    assert_eq!(engine.calls(), [MockCall::CreateDevTools(inspector)]);
}
