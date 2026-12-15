use std::collections::{BTreeMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Result;
use chrono::Utc;
use sunami_proto::{
    BufferId, BufferLifecycle, Direction, DownloadState, EngineEvent, EngineInputEvent,
    HistoryNodeId, InputMode, InternalBufferKind, JsDialogKind, KeyEvent, KeyEventKind,
    MouseButton, MouseEvent, MouseEventKind, PaneContentSnapshot, PaneId,
    PaneRenderSnapshot, PixelRect, RuntimeGen, SplitAxis, StatusBarSnapshot, StorageContext,
    ViewportSpec, WindowId, WindowRenderSnapshot,
};

use crate::buffer::{FrameMeta, WebBuffer};
use crate::command::{CommandRegistry, CommandScope};
use crate::config::{Config, RestorePolicy, UserScript, UserScriptRunAt, UserStyle};
use crate::engine::{CreateRuntimeParams, EngineAdapter, FindQuery};
use crate::history::HistoryTree;
use crate::internal_buffers::{InternalRowAction, build_internal_buffer_view, render_snapshot};
use crate::keymap::{KeyStroke, KeymapManager, ResolveResult};
use crate::modes::{
    AutoModeMatcher, DEFAULT_DARK_MODE_CSS, HookBus, HookEvent, ModeRegistry,
};
use crate::pane::{PaneTarget, PaneTree, ViewportOwnershipMap};
use crate::prompt::{
    PromptActionEntry, PromptActionKind, PromptCandidate, PromptKind, PromptOutcome, PromptSession,
};
use crate::session::{SavedBuffer, SavedPane, SavedWindow, SessionSnapshot, SessionStore};
use crate::storage::{DownloadRecord, SqliteStore};

mod hints;
pub use hints::HintQuery;

#[derive(Clone, Copy)]
struct CommandTarget {
    window_id: WindowId,
    buffer_id: Option<BufferId>,
}

#[derive(Debug, Clone)]
pub struct ClosedBufferRecord {
    pub context: StorageContext,
    pub history: HistoryTree,
    pub modes: Vec<String>,
    pub is_pinned: bool,
}

#[derive(Debug)]
pub struct WindowState {
    pub id: WindowId,
    pub pane_tree: PaneTree,
    pub cols: u16,
    pub rows: u16,
    pub cell_w: u16,
    pub cell_h: u16,
    pub dpr: f64,
    pub prompt: Option<PromptSession>,
    queued_prompts: VecDeque<PromptSession>,
    pub pending_chord: Vec<KeyStroke>,
    pub mouse_enabled: bool,
    pub echo_message: Option<String>,
    pub focused: bool,
    pub default_context: StorageContext,
    pub ssh_disconnected: bool,
    pub ssh_host: Option<String>,
    pub last_focused_web_buffer: Option<BufferId>,
    pub supports_patches: bool,
}

#[derive(Debug, PartialEq)]
struct ViewportState {
    generation: RuntimeGen,
    owner: Option<(WindowId, PaneId, ViewportSpec)>,
    viewers: Vec<(WindowId, PaneId)>,
    allow_partial: bool,
}

/// Side effects returned from `BrowserApp` to the daemon server loop.
#[derive(Debug, Clone)]
pub enum AppEffect {
    QueryHints(HintQuery),
    RenderWindow(WindowId),
    BroadcastFrame {
        windows: Vec<WindowId>,
        buffer_id: BufferId,
        runtime_gen: RuntimeGen,
        shm_name: String,
        byte_len: usize,
        width_px: u32,
        height_px: u32,
        seq: u64,
        dirty_rect: Option<PixelRect>,
    },
    ClipboardCopy {
        window_id: WindowId,
        text: String,
        osc52: bool,
    },
    SetMouseCapture {
        window_id: WindowId,
        enabled: bool,
    },
    ReconnectSsh {
        window_id: WindowId,
    },
    SaveSession,
    ClientDetached(WindowId),
    ReloadEngine,
    ShutdownDaemon,
}

/// Central Nyxt-architecture browser coordinator decoupled behind `EngineAdapter`.
pub struct BrowserApp<E: EngineAdapter> {
    pub engine: Arc<E>,
    pub engine_display_scale: f64,
    pub config_dir: PathBuf,
    pub data_dir: PathBuf,
    pub config: Config,
    pub user_scripts: Vec<UserScript>,
    pub user_styles: Vec<UserStyle>,
    pub sqlite: SqliteStore,
    pub session_store: SessionStore,
    pub commands: CommandRegistry,
    pub modes: ModeRegistry,
    pub auto_mode: AutoModeMatcher,
    pub keymaps: KeymapManager,
    pub hooks: HookBus,
    pub buffers: BTreeMap<BufferId, WebBuffer>,
    pub windows: BTreeMap<WindowId, WindowState>,
    pub viewport_owners: ViewportOwnershipMap,
    applied_viewports: BTreeMap<BufferId, ViewportState>,
    pub closed_stack: Vec<ClosedBufferRecord>,
    pub downloads: Vec<DownloadRecord>,
    pub messages: Vec<String>,
    pub last_find: Option<(BufferId, String)>,
    pub engine_recovering: bool,
    pub unrouted_partitions: HashSet<String>,
    released_ssh_partitions: Vec<String>,
    pending_hints: BTreeMap<BufferId, hints::PendingHints>,
    restored_windows: Vec<SavedWindow>,
    restored_active: Option<BufferId>,
    next_buffer_id: u64,
    next_window_id: u64,
    next_pane_id: u64,
    clipboard_fallback: String,
}

impl<E: EngineAdapter> BrowserApp<E> {
    pub fn new(
        engine: Arc<E>,
        config_dir: PathBuf,
        data_dir: PathBuf,
        sqlite: SqliteStore,
    ) -> Result<Self> {
        let bundle = Config::load_bundle(&config_dir)?;
        let mut keymaps = KeymapManager::new(bundle.config.keymap.scheme);
        if let Err(e) = keymaps.apply_overrides(
            &bundle.config.keymap.normal,
            &bundle.config.keymap.insert,
            &bundle.config.keymap.emacs,
        ) {
            tracing::warn!("keymap override error: {e}");
        }
        let session_store = SessionStore::new(&data_dir);
        let downloads = sqlite.list_downloads().unwrap_or_default();

        let mut app = Self {
            engine,
            engine_display_scale: 1.0,
            config_dir,
            data_dir,
            config: bundle.config,
            user_scripts: bundle.user_scripts,
            user_styles: bundle.user_styles,
            sqlite,
            session_store,
            commands: CommandRegistry::new(),
            modes: ModeRegistry::new(),
            auto_mode: AutoModeMatcher::new(bundle.auto_rules),
            keymaps,
            hooks: HookBus::default(),
            buffers: BTreeMap::new(),
            windows: BTreeMap::new(),
            viewport_owners: ViewportOwnershipMap::default(),
            applied_viewports: BTreeMap::new(),
            closed_stack: Vec::new(),
            downloads,
            messages: Vec::new(),
            last_find: None,
            engine_recovering: false,
            unrouted_partitions: HashSet::new(),
            released_ssh_partitions: Vec::new(),
            pending_hints: BTreeMap::new(),
            restored_windows: vec![],
            restored_active: None,
            next_buffer_id: 1,
            next_window_id: 1,
            next_pane_id: 1,
            clipboard_fallback: String::new(),
        };

        app.restore_session_if_configured();
        Ok(app)
    }

    fn restore_session_if_configured(&mut self) {
        if self.config.general.restore_session == RestorePolicy::None {
            return;
        }
        let (maybe_snap, warnings) = self.session_store.load();
        for w in warnings {
            self.push_message(w);
        }
        let Some(snap) = maybe_snap else {
            return;
        };
        let now = Utc::now().timestamp();
        let default_mode = self.default_input_mode();
        self.restored_windows = snap.windows;
        self.restored_active = snap.active_buffer_id;
        for saved in snap.buffers {
            if saved.context.is_ephemeral() {
                continue;
            }
            let id = saved.id;
            self.next_buffer_id = self.next_buffer_id.max(id.0 + 1);
            let buf = WebBuffer::from_restored(
                id,
                saved.context,
                saved.history,
                saved.modes,
                saved.is_pinned,
                now,
                default_mode,
            );
            self.buffers.insert(id, buf);
        }
        if !self.buffers.is_empty() {
            self.push_message(format!("Restored {} lazy buffer(s).", self.buffers.len()));
        }
    }

    pub fn push_message(&mut self, msg: impl Into<String>) {
        let msg = msg.into();
        self.messages.push(msg);
        if self.messages.len() > 500 {
            let excess = self.messages.len() - 500;
            self.messages.drain(..excess);
        }
    }

    fn default_input_mode(&self) -> InputMode {
        InputMode::Normal
    }

    fn alloc_buffer_id(&mut self) -> BufferId {
        let id = BufferId(self.next_buffer_id);
        self.next_buffer_id += 1;
        id
    }

    fn alloc_window_id(&mut self) -> WindowId {
        let id = WindowId(self.next_window_id);
        self.next_window_id += 1;
        id
    }

    fn alloc_pane_id(&mut self) -> PaneId {
        let id = PaneId(self.next_pane_id);
        self.next_pane_id += 1;
        id
    }

    pub async fn attach_window(
        &mut self,
        cols: u16,
        rows: u16,
        cell_w: u16,
        cell_h: u16,
        dpr: f64,
        initial_urls: Vec<String>,
        context: StorageContext,
        ssh_host: Option<String>,
        supports_patches: bool,
    ) -> Result<(WindowId, WindowRenderSnapshot)> {
        let dpr = resolve_effective_dpr(dpr, self.engine_display_scale, cell_w, cell_h);
        let now = Utc::now().timestamp();
        if let Some(profile) = context.profile_id() {
            let _ = self.sqlite.ensure_profile(profile, now);
        }

        let first_new_buffer = self.next_buffer_id;
        let restore_index = self.restored_windows.iter()
            .position(|w| initial_urls.is_empty() && w.context == context);
        let restored = restore_index.and_then(|i|
            self.restored_windows[i].layout.clone().retained(&|id|
                self.buffers.get(&id).is_some_and(|b| b.context == context)));
        let mut target_buf_id = None;
        for raw_url in initial_urls {
            let url = self.config.resolve_url_or_search(&raw_url);
            let id = self.create_buffer_record(context.clone(), url);
            if target_buf_id.is_none() {
                target_buf_id = Some(id);
            }
        }

        let mut pane_tree = if let Some(layout) = restored {
            layout.into_tree(|| self.alloc_pane_id())
        } else {
            let id = target_buf_id.or_else(|| self.restored_active.filter(|id|
                self.buffers.get(id).is_some_and(|b| b.context == context)))
                .or_else(|| self.buffers.values().find(|b| b.context == context).map(|b| b.id))
                .unwrap_or_else(|| self.create_buffer_record(context.clone(), self.config.general.homepage.clone()));
            PaneTree::new(self.alloc_pane_id(), PaneTarget::WebBuffer(id))
        };
        let win_id = self.alloc_window_id();
        let PaneTarget::WebBuffer(buf_id) = pane_tree.focused_leaf().target else { unreachable!() };
        let mut visible: Vec<_> = pane_tree.root.leaves().into_iter().filter_map(|leaf| match leaf.target {
            PaneTarget::WebBuffer(id) => Some((leaf.id, id)),
            _ => None,
        }).collect();
        visible.sort_by_key(|(pid, _)| *pid == pane_tree.focused_pane);
        pane_tree.compute_layout(cols, rows, cell_w, cell_h, 0);

        let win = WindowState {
            id: win_id,
            pane_tree,
            cols,
            rows,
            cell_w,
            cell_h,
            dpr,
            prompt: None,
            queued_prompts: VecDeque::new(),
            pending_chord: Vec::new(),
            mouse_enabled: self.config.mouse.enabled_on_start,
            echo_message: None,
            focused: true,
            default_context: context,
            ssh_disconnected: false,
            ssh_host,
            last_focused_web_buffer: Some(buf_id),
            supports_patches,
        };
        let prior_owners = self.viewport_owners.clone();
        let mut started = Vec::new();
        self.windows.insert(win_id, win);
        let attached: Result<()> = async {
            for &(pane_id, id) in &visible {
                let existing = self.buffers[&id].active_runtime;
                self.viewport_owners.set_owner(id, win_id, pane_id);
                self.ensure_pane_buffer_awake(win_id, pane_id).await?;
                if existing.is_none() && self.buffers[&id].active_runtime.is_some() {
                    started.push(id);
                }
            }
            Ok(())
        }.await;
        if let Err(err) = attached {
            self.windows.remove(&win_id);
            self.viewport_owners = prior_owners;
            for id in started {
                self.applied_viewports.remove(&id);
                if let Some(generation) = self.buffers.get_mut(&id).and_then(WebBuffer::suspend) {
                    let _ = self.engine.destroy_runtime(id, generation).await;
                }
            }
            self.buffers.retain(|id, _| id.0 < first_new_buffer);
            for (_, id) in visible {
                if let Some((wid, pid)) = self.viewport_owners.owner(id)
                    && self.buffers.get(&id).is_some_and(|b| b.active_runtime.is_some())
                {
                    let _ = self.ensure_pane_buffer_awake(wid, pid).await;
                }
            }
            let _ = self.reconcile_visibility_and_painting().await;
            return Err(err);
        }
        if let Some(i) = restore_index {
            self.restored_windows.remove(i);
        }
        let snap = self.snapshot_for_window(win_id).unwrap();
        Ok((win_id, snap))
    }

    pub async fn detach_window(&mut self, window_id: WindowId) -> Result<()> {
        self.cancel_page_requests(Some(window_id), None, true).await;
        self.windows.remove(&window_id);
        self.viewport_owners.remove_window(window_id);
        self.reconcile_visibility_and_painting().await?;
        Ok(())
    }

    pub async fn focus_window(&mut self, window_id: WindowId, focused: bool) -> Result<()> {
        if !focused {
            self.cancel_window_hints(window_id);
        }
        if let Some(win) = self.windows.get_mut(&window_id) {
            win.focused = focused;
            if focused && let PaneTarget::WebBuffer(id) = win.pane_tree.focused_leaf().target {
                self.viewport_owners.set_owner(id, window_id, win.pane_tree.focused_pane);
                self.reconcile_visibility_and_painting().await?;
            }
        }
        Ok(())
    }

    pub async fn resize_window(
        &mut self,
        window_id: WindowId,
        cols: u16,
        rows: u16,
        cell_w: u16,
        cell_h: u16,
        dpr: f64,
    ) -> Result<Vec<AppEffect>> {
        let dpr = resolve_effective_dpr(dpr, self.engine_display_scale, cell_w, cell_h);
        if let Some(win) = self.windows.get_mut(&window_id) {
            win.cols = cols;
            win.rows = rows;
            win.cell_w = cell_w;
            win.cell_h = cell_h;
            win.dpr = dpr;
            let prompt_rows = win.prompt.as_ref().map_or(0, PromptSession::desired_rows);
            win.pane_tree
                .compute_layout(cols, rows, cell_w, cell_h, prompt_rows);
            self.reconcile_visibility_and_painting().await?;
        }
        Ok(vec![AppEffect::RenderWindow(window_id)])
    }

    pub async fn open_urls(
        &mut self,
        urls: Vec<String>,
        context: StorageContext,
        background: bool,
    ) -> Result<(Vec<BufferId>, Vec<AppEffect>)> {
        // Only standalone CLI requests lack an invoking window.
        let target = self.windows.keys().next().copied().filter(|_| !background);
        self.open_urls_at(target, urls, context).await
    }

    /// Open in the specified window, or in the background when `foreground` is None.
    pub async fn open_urls_at(
        &mut self,
        foreground: Option<WindowId>,
        urls: Vec<String>,
        context: StorageContext,
    ) -> Result<(Vec<BufferId>, Vec<AppEffect>)> {
        if let Some(wid) = foreground && !self.windows.contains_key(&wid) {
            anyhow::bail!("unknown window {}", wid.0);
        }
        let mut created = Vec::new();
        for raw in urls {
            let resolved = self.config.resolve_url_or_search(&raw);
            let id = self.create_buffer_record(context.clone(), resolved);
            created.push(id);
        }
        let mut effects = Vec::new();
        if let (Some(wid), Some(&first_id)) = (foreground, created.first()) {
            self.focus_buffer_in_window(wid, first_id).await?;
        }
        self.buffer_list_changed(&mut effects);
        Ok((created, effects))
    }

    fn buffer_list_changed(&self, effects: &mut Vec<AppEffect>) {
        // The buffer count and *Buffers* view are shared across windows.
        effects.extend(self.windows.keys().copied().map(AppEffect::RenderWindow));
        effects.push(AppEffect::SaveSession);
    }

    fn create_buffer_record(&mut self, context: StorageContext, url: String) -> BufferId {
        let id = self.alloc_buffer_id();
        let now = Utc::now().timestamp();
        let default_modes = match &context {
            StorageContext::Profile { name } => self.config.default_modes_for_profile(name),
            StorageContext::Private { .. } | StorageContext::Ssh { .. } => {
                self.config.modes.defaults.clone()
            }
        };
        let buf = WebBuffer::new(
            id,
            context,
            url,
            default_modes,
            now,
            self.default_input_mode(),
        );
        self.buffers.insert(id, buf);
        self.hooks.emit(&HookEvent::BufferCreated { buffer_id: id });
        id
    }

    async fn ensure_pane_buffer_awake(
        &mut self,
        window_id: WindowId,
        pane_id: PaneId,
    ) -> Result<()> {
        let Some((buf_id, pixel_rect, dpr)) = self.windows.get(&window_id).and_then(|w| {
            let leaf = w.pane_tree.root.find_leaf(pane_id)?;
            if let PaneTarget::WebBuffer(bid) = leaf.target {
                Some((bid, leaf.pixel_rect, w.dpr))
            } else {
                None
            }
        }) else {
            return Ok(());
        };

        if self.engine_recovering || self.buffers.get(&buf_id).is_some_and(|b|
            self.unrouted_partitions.contains(&b.context.partition_name())) {
            return Ok(());
        }
        let need_create = self
            .buffers
            .get(&buf_id)
            .is_some_and(|b| b.active_runtime.is_none());

        if need_create {
            let Some(buf) = self.buffers.get_mut(&buf_id) else {
                return Ok(());
            };
            let permission_profile = buf.context.profile_id().map(str::to_owned);
            let allowed_permissions = self.sqlite.allowed_permissions(&buf.context)?;
            let runtime_gen = buf.begin_load();
            let partition = buf.context.partition_name();
            let url = buf.url.clone();
            let blocker_enabled = buf.has_mode("blocker-mode");
            let no_script_enabled = buf.has_mode("no-script-mode");
            let state = self.viewport_state(buf_id, Some(runtime_gen)).unwrap();
            let vp = state.owner.map(|(_, _, spec)| spec).unwrap_or(ViewportSpec {
                width_px: pixel_rect.width.max(320),
                height_px: pixel_rect.height.max(240),
                dpr,
            });
            if let Err(err) = self.engine.create_runtime(CreateRuntimeParams {
                    buffer_id: buf_id,
                    runtime_gen,
                    partition,
                    url,
                    viewport: vp,
                    permission_profile,
                    allowed_permissions,
                    clean_user_agent: self.config.general.clean_user_agent,
                    gpu_osr: self.config.general.gpu_osr,
                    max_fps: self.config.general.max_fps,
                    blocker_enabled,
                    no_script_enabled,
                    allow_partial: state.allow_partial,
                })
                .await
            {
                self.buffers.get_mut(&buf_id).unwrap().suspend();
                return Err(err);
            }
            self.applied_viewports.insert(buf_id, state);
        } else {
            self.sync_viewport(buf_id).await?;
        }

        Ok(())
    }

    /// Chromium renders a single surface. Keep prompt cropping local to the TTY
    /// and only allow deltas if every viewer can place that surface natively.
    fn viewport_state(
        &mut self,
        id: BufferId,
        generation: Option<RuntimeGen>,
    ) -> Option<ViewportState> {
        let mut viewers = Vec::new();
        let mut allow_partial = true;
        let mut first_spec = None;
        for (&wid, win) in &self.windows {
            let mut seen = false;
            for leaf in win.pane_tree.root.leaves() {
                if leaf.target != PaneTarget::WebBuffer(id) {
                    continue;
                }
                let rect = leaf.pixel_rect;
                let spec = (rect.width, rect.height, win.dpr);
                allow_partial &= !seen && win.supports_patches
                    && rect.width >= 320 && rect.height >= 240
                    && first_spec.is_none_or(|first| first == spec);
                first_spec.get_or_insert(spec);
                seen = true;
                viewers.push((wid, leaf.id));
            }
        }
        self.viewport_owners.reconcile(id, &viewers);
        let generation = generation?;
        let owner = self.viewport_owners.owner(id).map(|(wid, pid)| {
            let win = &self.windows[&wid];
            let rect = win.pane_tree.root.find_leaf(pid).unwrap().pixel_rect;
            (wid, pid, ViewportSpec {
                width_px: rect.width.max(320),
                height_px: rect.height.max(240),
                dpr: win.dpr,
            })
        });
        Some(ViewportState { generation, owner, viewers, allow_partial: owner.is_some() && allow_partial })
    }

    async fn sync_viewport(&mut self, id: BufferId) -> Result<()> {
        let generation = self.buffers.get(&id).and_then(|b| b.active_runtime);
        let Some(next) = self.viewport_state(id, generation) else {
            self.applied_viewports.remove(&id);
            return Ok(());
        };
        if self.applied_viewports.get(&id) == Some(&next) {
            return Ok(());
        }
        // Invalidate before the first RPC. A partially applied change (e.g. a
        // failed second attach) must not prevent the old layout being restored.
        let prior = self.applied_viewports.remove(&id).filter(|p| p.generation == next.generation);
        let prev_owner = prior.as_ref().and_then(|p| p.owner);
        if let Some((_, _, spec)) = next.owner && prev_owner.map(|(_, _, vp)| vp) != Some(spec) {
            self.engine.resize_viewport(id, next.generation, spec).await?;
        }
        if prior.as_ref().is_none_or(|p| {
            p.owner.is_some() != next.owner.is_some() || p.allow_partial != next.allow_partial
        }) {
            self.engine.set_painting(id, next.generation, next.owner.is_some(), next.allow_partial).await?;
        }
        // A resize invalidates the worker's surface already. A new viewer or
        // ownership transfer may have no paint at all on a static page.
        if let Some((wid, pid, _)) = next.owner
            && (prev_owner.map(|(w, p, _)| (w, p)) != Some((wid, pid))
                || prior.as_ref().is_some_and(|p| next.viewers.iter().any(|v| !p.viewers.contains(v))))
        {
            self.engine.request_full_frame(id, next.generation).await?;
        }
        self.applied_viewports.insert(id, next);
        Ok(())
    }

    async fn reconcile_visibility_and_painting(&mut self) -> Result<()> {
        let ids: Vec<_> = self.buffers.iter()
            .filter_map(|(&id, b)| (b.active_runtime.is_some() || self.viewport_owners.owner(id).is_some()).then_some(id))
            .collect();
        for id in ids {
            self.sync_viewport(id).await?;
        }
        Ok(())
    }

    pub async fn sync_blocklists(&self) -> Result<usize> {
        let mut rules = Vec::new();
        for dir in [
            self.data_dir.join("blocklists"),
            self.config_dir.join("blocklists"),
        ] {
            if !dir.exists() {
                continue;
            }
            let Ok(rd) = std::fs::read_dir(&dir) else {
                continue;
            };
            let mut files: Vec<PathBuf> = rd
                .filter_map(Result::ok)
                .map(|e| e.path())
                .filter(|p| p.extension().is_some_and(|ext| ext == "txt"))
                .collect();
            files.sort();
            for path in files {
                if let Ok(raw) = std::fs::read_to_string(&path) {
                    for line in raw.lines() {
                        let trimmed = line.trim();
                        if !trimmed.is_empty()
                            && !trimmed.starts_with('!')
                            && !trimmed.starts_with('#')
                        {
                            rules.push(trimmed.to_string());
                        }
                    }
                }
            }
        }
        let count = rules.len();
        self.engine.update_blocker_rules(rules).await?;
        Ok(count)
    }

    pub async fn focus_buffer_in_window(
        &mut self,
        window_id: WindowId,
        buffer_id: BufferId,
    ) -> Result<()> {
        if !self.buffers.contains_key(&buffer_id) {
            return Ok(());
        }
        let now = Utc::now().timestamp();
        let (pane_id, prev_buf_id) = if let Some(win) = self.windows.get_mut(&window_id) {
            let leaf = win.pane_tree.focused_leaf_mut();
            let prev = match leaf.target {
                PaneTarget::WebBuffer(id) if id != buffer_id => Some(id),
                _ => None,
            };
            leaf.target = PaneTarget::WebBuffer(buffer_id);
            win.last_focused_web_buffer = Some(buffer_id);
            (leaf.id, prev)
        } else {
            return Ok(());
        };
        if let Some(prev_id) = prev_buf_id
            && let Some(prev_buf) = self.buffers.get_mut(&prev_id)
        {
            prev_buf.last_active_at = now;
        }
        if let Some(buf) = self.buffers.get_mut(&buffer_id) {
            buf.last_active_at = now;
        }
        self.viewport_owners.set_owner(buffer_id, window_id, pane_id);
        self.ensure_pane_buffer_awake(window_id, pane_id).await?;
        self.reconcile_visibility_and_painting().await?;
        let _ = self.run_idle_sleep_sweep(now).await;
        Ok(())
    }

    pub async fn handle_key_input(
        &mut self,
        window_id: WindowId,
        key: KeyEvent,
    ) -> Result<Vec<AppEffect>> {
        let cleared_echo = if key.kind != KeyEventKind::Release {
            self.windows
                .get_mut(&window_id)
                .is_some_and(|w| w.echo_message.take().is_some())
        } else {
            false
        };

        if self.queue_hint_input(window_id, hints::Input::Key(&key)) {
            return Ok(vec![]);
        }

        // Prompt Buffer owns all keyboard input while open.
        if self
            .windows
            .get(&window_id)
            .is_some_and(|w| w.prompt.is_some())
        {
            return self.handle_prompt_key(window_id, key).await;
        }

        let Some((target, input_mode)) = self.focused_target_and_mode(window_id) else {
            return Ok(vec![]);
        };
        if key.kind == KeyEventKind::Release {
            if matches!(input_mode, InputMode::Insert | InputMode::Passthrough)
                && let PaneTarget::WebBuffer(bid) = target
                && let Some(rg) = self.buffers.get(&bid).and_then(|b| b.active_runtime)
            {
                self.engine
                    .send_input(
                        bid,
                        rg,
                        EngineInputEvent::KeyUp {
                            code: key.code,
                            modifiers: key.modifiers,
                        },
                    )
                    .await?;
            }
            return Ok(vec![]);
        }

        let is_internal = matches!(target, PaneTarget::InternalBuffer(_));
        let stroke = KeyStroke::from_event(&key);

        let mut chord = self
            .windows
            .get(&window_id)
            .map(|w| w.pending_chord.clone())
            .unwrap_or_default();
        chord.push(stroke);

        match self.keymaps.resolve(input_mode, is_internal, &chord) {
            ResolveResult::Exact(cmd) => {
                if let Some(w) = self.windows.get_mut(&window_id) {
                    w.pending_chord.clear();
                }
                if cmd == "vi-normal-mode"
                    && input_mode == InputMode::Insert
                    && self.config.keymap.escape_blurs_input
                    && let PaneTarget::WebBuffer(bid) = target
                    && let Some(rg) = self.buffers.get(&bid).and_then(|b| b.active_runtime)
                {
                    let _ = self
                        .engine
                        .execute_script(bid, rg, "document.activeElement?.blur?.();")
                        .await;
                }
                let target = self.focused_command_target(window_id);
                self.execute_command_effects(target, &cmd, &[]).await
            }
            ResolveResult::Prefix => {
                if let Some(w) = self.windows.get_mut(&window_id) {
                    w.pending_chord = chord;
                }
                Ok(vec![AppEffect::RenderWindow(window_id)])
            }
            ResolveResult::Unbound => {
                if let Some(w) = self.windows.get_mut(&window_id) {
                    w.pending_chord.clear();
                }
                if matches!(input_mode, InputMode::Insert | InputMode::Passthrough)
                    && let PaneTarget::WebBuffer(bid) = target
                    && let Some(rg) = self.buffers.get(&bid).and_then(|b| b.active_runtime)
                {
                    if let Some(text) = &key.text
                        && !key.modifiers.ctrl
                        && !key.modifiers.alt
                        && !key.modifiers.meta
                        && text.chars().any(|c| !c.is_ascii() || c == '\n')
                    {
                        self.engine.insert_text(bid, rg, text).await?;
                    } else {
                        self.engine
                            .send_input(
                                bid,
                                rg,
                                EngineInputEvent::KeyDown {
                                    code: key.code,
                                    modifiers: key.modifiers,
                                    repeat: key.kind == KeyEventKind::Repeat,
                                },
                            )
                            .await?;
                    }
                }
                Ok(if cleared_echo {
                    vec![AppEffect::RenderWindow(window_id)]
                } else {
                    vec![]
                })
            }
        }
    }

    pub async fn handle_text_input(
        &mut self,
        window_id: WindowId,
        text: String,
    ) -> Result<Vec<AppEffect>> {
        if self.queue_hint_input(window_id, hints::Input::Text(&text)) {
            return Ok(vec![]);
        }
        if let Some(win) = self.windows.get_mut(&window_id)
            && let Some(prompt) = &mut win.prompt
        {
            let outcome = prompt.insert_text(&text);
            return self.process_prompt_outcome(window_id, outcome).await;
        }
        if let Some((PaneTarget::WebBuffer(bid), mode)) = self.focused_target_and_mode(window_id)
            && matches!(mode, InputMode::Insert | InputMode::Passthrough)
            && let Some(rg) = self.buffers.get(&bid).and_then(|b| b.active_runtime)
        {
            self.engine.insert_text(bid, rg, &text).await?;
        }
        Ok(vec![])
    }

    pub async fn handle_mouse_input(
        &mut self,
        window_id: WindowId,
        mouse: MouseEvent,
    ) -> Result<Vec<AppEffect>> {
        let Some((clicked_pane_id, target, pane_px, dpr)) = self.windows.get(&window_id).and_then(|w| {
            let p = w.pane_tree.pane_at_pixel(mouse.x_px, mouse.y_px)?;
            Some((p.id, p.target.clone(), p.pixel_rect, w.dpr))
        }) else {
            return Ok(vec![]);
        };

        let mut effects = Vec::new();
        if mouse.kind == MouseEventKind::Down
            && let Some(win) = self.windows.get_mut(&window_id)
            && (win.pane_tree.focused_pane != clicked_pane_id
                || matches!(target, PaneTarget::WebBuffer(id)
                    if !self.viewport_owners.is_owner(id, window_id, clicked_pane_id)))
        {
            win.pane_tree.focused_pane = clicked_pane_id;
            if let PaneTarget::WebBuffer(bid) = target {
                win.last_focused_web_buffer = Some(bid);
                self.viewport_owners
                    .set_owner(bid, window_id, clicked_pane_id);
                self.ensure_pane_buffer_awake(window_id, clicked_pane_id).await?;
            }
            effects.push(AppEffect::RenderWindow(window_id));
        }

        match target {
            PaneTarget::WebBuffer(bid) => {
                if let Some(rg) = self.buffers.get(&bid).and_then(|b| b.active_runtime) {
                    let viewport = self.applied_viewports.get(&bid)
                        .and_then(|state| state.owner.map(|(_, _, spec)| spec))
                        .unwrap_or(ViewportSpec { width_px: pane_px.width, height_px: pane_px.height, dpr });
                    let scaled = crate::pane::map_mouse_to_viewport(mouse, pane_px, viewport);
                    self.engine
                        .send_input(bid, rg, EngineInputEvent::Mouse { mouse: scaled })
                        .await?;
                }
            }
            PaneTarget::InternalBuffer(_) => {
                if mouse.kind == MouseEventKind::Wheel {
                    let delta = match mouse.button {
                        MouseButton::WheelUp => -3isize,
                        MouseButton::WheelDown => 3isize,
                        _ => 0,
                    };
                    if delta != 0 {
                        self.move_internal_selection(window_id, delta);
                        effects.push(AppEffect::RenderWindow(window_id));
                    }
                }
            }
        }
        Ok(effects)
    }

    async fn handle_prompt_key(
        &mut self,
        window_id: WindowId,
        key: KeyEvent,
    ) -> Result<Vec<AppEffect>> {
        let outcome = {
            let Some(win) = self.windows.get_mut(&window_id) else {
                return Ok(vec![]);
            };
            let Some(prompt) = &mut win.prompt else {
                return Ok(vec![]);
            };
            prompt.handle_key(&key)
        };
        self.process_prompt_outcome(window_id, outcome).await
    }

    async fn process_prompt_outcome(
        &mut self,
        window_id: WindowId,
        outcome: PromptOutcome,
    ) -> Result<Vec<AppEffect>> {
        match outcome {
            PromptOutcome::Continue => Ok(vec![AppEffect::RenderWindow(window_id)]),
            PromptOutcome::LiveInputChanged(_) => {
                let live_hint_update = self.windows.get(&window_id).and_then(|w| {
                    let p = w.prompt.as_ref()?;
                    if let PromptKind::FollowHint { buffer_id, .. } = p.kind {
                        Some((buffer_id, p.matching_hint_ids()))
                    } else {
                        None
                    }
                });
                if let Some((bid, ids)) = live_hint_update
                    && let Some(rg) = self.buffers.get(&bid).and_then(|b| b.active_runtime)
                {
                    let _ = self.engine.filter_hints(bid, rg, ids).await;
                }
                let live_find_update = self.windows.get(&window_id).and_then(|w| {
                    let p = w.prompt.as_ref()?;
                    if let PromptKind::FindInPage { buffer_id, forward } = p.kind {
                        Some((buffer_id, forward, p.input.clone()))
                    } else {
                        None
                    }
                });
                if let Some((bid, forward, text)) = live_find_update
                    && let Some(rg) = self.buffers.get(&bid).and_then(|b| b.active_runtime)
                    && !text.is_empty()
                {
                    let _ = self
                        .engine
                        .find_in_page(
                            bid,
                            rg,
                            FindQuery {
                                text,
                                forward,
                                match_case: false,
                                find_next: false,
                                stop: false,
                            },
                        )
                        .await;
                }
                self.recompute_window_layout(window_id);
                Ok(vec![AppEffect::RenderWindow(window_id)])
            }
            PromptOutcome::Cancelled => {
                let kind = self.take_prompt(window_id).map(|p| p.kind);
                match kind {
                    Some(PromptKind::FollowHint { buffer_id, .. }) => {
                        if let Some(rg) = self.buffers.get(&buffer_id).and_then(|b| b.active_runtime)
                        {
                            let _ = self.engine.clear_hints(buffer_id, rg).await;
                        }
                    }
                    Some(PromptKind::FindInPage { buffer_id, forward }) => {
                        if let Some(rg) = self.buffers.get(&buffer_id).and_then(|b| b.active_runtime)
                        {
                            let _ = self
                                .engine
                                .find_in_page(
                                    buffer_id,
                                    rg,
                                    FindQuery {
                                        text: String::new(),
                                        forward,
                                        match_case: false,
                                        find_next: false,
                                        stop: true,
                                    },
                                )
                                .await;
                        }
                    }
                    Some(kind) => {
                        self.dismiss_page_request(kind).await;
                    }
                    None => {}
                }
                self.recompute_window_layout(window_id);
                Ok(vec![AppEffect::RenderWindow(window_id)])
            }
            PromptOutcome::Execute {
                action,
                input,
                targets,
            } => {
                let session = self.take_prompt(window_id);
                self.recompute_window_layout(window_id);
                let Some(session) = session else {
                    return Ok(vec![]);
                };
                self.execute_prompt_action(window_id, session.kind, action, input, targets)
                    .await
            }
        }
    }

    async fn execute_prompt_action(
        &mut self,
        window_id: WindowId,
        kind: PromptKind,
        action: PromptActionKind,
        input: String,
        targets: Vec<PromptCandidate>,
    ) -> Result<Vec<AppEffect>> {
        let mut effects = vec![AppEffect::RenderWindow(window_id)];

        let clear_hint_buffer = if let PromptKind::FollowHint { buffer_id, .. } = &kind {
            Some(*buffer_id)
        } else {
            None
        };

        match action {
            PromptActionKind::NavigateCurrent => {
                let raw = targets
                    .first()
                    .and_then(|t| t.payload.get("url").and_then(|u| u.as_str()))
                    .map(str::to_string)
                    .unwrap_or(input);
                let url = self.config.resolve_url_or_search(&raw);
                if let Some(bid) = self.focused_web_buffer_id(window_id) {
                    self.navigate_buffer(bid, &url).await?;
                    effects.push(AppEffect::SaveSession);
                } else {
                    let ctx = self.window_context(window_id);
                    let (_, mut open_eff) = self.open_urls_at(Some(window_id), vec![url], ctx).await?;
                    effects.append(&mut open_eff);
                }
            }
            PromptActionKind::OpenNewBuffer { background } => {
                let ctx = self.window_context(window_id);
                let urls: Vec<String> = if targets.is_empty() {
                    vec![input]
                } else {
                    targets
                        .iter()
                        .filter_map(|t| t.payload.get("url").and_then(|u| u.as_str()).map(str::to_string))
                        .collect()
                };
                let target = (!background).then_some(window_id);
                let (_, mut open_eff) = self.open_urls_at(target, urls, ctx).await?;
                effects.append(&mut open_eff);
            }
            PromptActionKind::OpenNewPrivateBuffer => {
                let raw = targets
                    .first()
                    .and_then(|t| t.payload.get("url").and_then(|u| u.as_str()))
                    .map(str::to_string)
                    .unwrap_or(input);
                let ctx = StorageContext::Private {
                    id: uuid::Uuid::new_v4().to_string(),
                };
                let (_, mut open_eff) = self.open_urls_at(Some(window_id), vec![raw], ctx).await?;
                effects.append(&mut open_eff);
            }
            PromptActionKind::OpenInSplit => {
                let raw = targets
                    .first()
                    .and_then(|t| t.payload.get("url").and_then(|u| u.as_str()))
                    .map(str::to_string)
                    .unwrap_or(input);
                let ctx = self.window_context(window_id);
                let resolved = self.config.resolve_url_or_search(&raw);
                let bid = self.create_buffer_record(ctx, resolved);
                self.split_window_with_target(
                    window_id,
                    SplitAxis::Horizontal,
                    PaneTarget::WebBuffer(bid),
                )
                .await?;
                self.buffer_list_changed(&mut effects);
            }
            PromptActionKind::SwitchBuffer => {
                if let Some(t) = targets.first()
                    && let Some(bid) = t.payload.get("buffer_id").and_then(|v| v.as_u64())
                {
                    self.focus_buffer_in_window(window_id, BufferId(bid)).await?;
                }
            }
            PromptActionKind::SuspendBuffer => {
                for t in &targets {
                    if let Some(bid) = t.payload.get("buffer_id").and_then(|v| v.as_u64()) {
                        self.suspend_buffer(BufferId(bid)).await?;
                    }
                }
            }
            PromptActionKind::DeleteBuffer => {
                for t in &targets {
                    if let Some(bid) = t.payload.get("buffer_id").and_then(|v| v.as_u64()) {
                        self.delete_buffer(BufferId(bid)).await?;
                    }
                }
                self.buffer_list_changed(&mut effects);
            }
            PromptActionKind::RunCommand => {
                if let Some(t) = targets.first()
                    && let Some(cmd) = t.payload.get("command").and_then(|v| v.as_str())
                {
                    let target = self.focused_command_target(window_id);
                    let mut cmd_eff = self.execute_command_effects(target, cmd, &[]).await?;
                    effects.append(&mut cmd_eff);
                }
            }
            PromptActionKind::ClickHint { new_tab } => {
                if let PromptKind::FollowHint { buffer_id, .. } = kind
                    && let Some(rg) = self.buffers.get(&buffer_id).and_then(|b| b.active_runtime)
                {
                    for t in &targets {
                        if let Some(hid) = t.payload.get("hint_id").and_then(|v| v.as_u64()) {
                            self.engine
                                .click_hint(buffer_id, rg, hid as u32, new_tab)
                                .await?;
                        }
                    }
                }
            }
            PromptActionKind::CopyUrl => {
                let urls: Vec<String> = targets
                    .iter()
                    .filter_map(|t| t.payload.get("url").and_then(|u| u.as_str()).map(str::to_string))
                    .collect();
                if !urls.is_empty() {
                    let joined = urls.join("\n");
                    self.copy_text_effect(window_id, joined, &mut effects);
                }
            }
            PromptActionKind::JumpToHeading => {
                if let PromptKind::JumpToHeading { buffer_id } = kind
                    && let Some(t) = targets.first()
                    && let Some(y_px) = t.payload.get("y_px").and_then(|v| v.as_f64())
                    && let Some(rg) = self.buffers.get(&buffer_id).and_then(|b| b.active_runtime)
                {
                    self.engine.scroll_to_y(buffer_id, rg, y_px).await?;
                }
            }
            PromptActionKind::JumpToHistoryNode => {
                if let Some(t) = targets.first()
                    && let (Some(bid), Some(nid)) = (
                        t.payload.get("buffer_id").and_then(|v| v.as_u64()),
                        t.payload.get("node_id").and_then(|v| v.as_u64()),
                    )
                {
                    self.jump_to_history_node(BufferId(bid), HistoryNodeId(nid))
                        .await?;
                }
            }
            PromptActionKind::SaveBookmark => {
                if let PromptKind::SetBookmark {
                    buffer_id,
                    url,
                    title,
                } = kind
                {
                    let profile = self
                        .buffers
                        .get(&buffer_id)
                        .and_then(|b| b.context.profile_id().map(str::to_string))
                        .unwrap_or_else(|| self.config.general.default_profile.clone());
                    let now = Utc::now().timestamp();
                    self.sqlite
                        .add_bookmark(&profile, &url, &title, input.trim(), now)?;
                    self.set_echo(window_id, format!("Bookmarked {url}"));
                }
            }
            PromptActionKind::OpenBookmark => {
                if let Some(t) = targets.first()
                    && let Some(url) = t.payload.get("url").and_then(|v| v.as_str())
                    && let Some(bid) = self.focused_web_buffer_id(window_id)
                {
                    self.navigate_buffer(bid, url).await?;
                }
            }
            PromptActionKind::DeleteBookmark => {
                let profile = self.active_profile_id(window_id);
                for t in &targets {
                    if let Some(url) = t.payload.get("url").and_then(|v| v.as_str()) {
                        let _ = self.sqlite.delete_bookmark(&profile, url);
                    }
                }
                self.set_echo(window_id, format!("Deleted {} bookmark(s)", targets.len()));
            }
            PromptActionKind::SubmitFiles => {
                if let PromptKind::FileChooser { req_id, .. } = kind {
                    let paths: Vec<PathBuf> = if !targets.is_empty() {
                        targets
                            .iter()
                            .filter_map(|t| {
                                t.payload
                                    .get("path")
                                    .and_then(|p| p.as_str())
                                    .map(expand_tilde_path)
                            })
                            .collect()
                    } else if !input.trim().is_empty() {
                        vec![expand_tilde_path(input.trim())]
                    } else {
                        vec![]
                    };
                    self.engine.respond_file_chooser(req_id, paths).await?;
                }
            }
            PromptActionKind::SubmitPermission | PromptActionKind::RememberPermission { .. } => {
                if let PromptKind::PermissionPrompt { req_id, buffer_id, origin, embedder, permission, .. } = kind {
                    let (allow, persist) = match action {
                        PromptActionKind::RememberPermission { allow } => (allow, true),
                        _ => match targets.first().map(|target| target.id.as_str()) {
                            Some("allow_once") => (true, false),
                            Some("allow_always") => (true, true),
                            _ => (false, false),
                        },
                    };
                    if persist && let Some(buf) = self.buffers.get(&buffer_id) {
                        let _ = self.sqlite.set_permission(
                            &buf.context, &origin, &embedder, &permission, allow, Utc::now().timestamp(),
                        );
                    }
                    self.engine.respond_permission(req_id, allow, persist).await?;
                }
            }
            PromptActionKind::JsDialogAccept => {
                if let PromptKind::JsDialogPrompt { req_id, kind: dkind, .. } = kind {
                    let text = if dkind == JsDialogKind::Prompt {
                        Some(input)
                    } else {
                        None
                    };
                    self.engine.respond_dialog(req_id, true, text).await?;
                }
            }
            PromptActionKind::JsDialogDismiss => {
                if let PromptKind::JsDialogPrompt { req_id, .. } = kind {
                    self.engine.respond_dialog(req_id, false, None).await?;
                }
            }
            PromptActionKind::FindInPage => {
                if let PromptKind::FindInPage { buffer_id, forward } = kind
                    && let Some(rg) = self.buffers.get(&buffer_id).and_then(|b| b.active_runtime)
                {
                    if input.is_empty() {
                        let _ = self
                            .engine
                            .find_in_page(
                                buffer_id,
                                rg,
                                FindQuery {
                                    text: String::new(),
                                    forward,
                                    match_case: false,
                                    find_next: false,
                                    stop: true,
                                },
                            )
                            .await;
                        self.last_find = None;
                    } else {
                        self.last_find = Some((buffer_id, input.clone()));
                        self.engine
                            .find_in_page(
                                buffer_id,
                                rg,
                                FindQuery {
                                    text: input,
                                    forward,
                                    match_case: false,
                                    find_next: true,
                                    stop: false,
                                },
                            )
                            .await?;
                    }
                }
            }
        }
        if let Some(buffer_id) = clear_hint_buffer
            && let Some(rg) = self.buffers.get(&buffer_id).and_then(|b| b.active_runtime)
        {
            let _ = self.engine.clear_hints(buffer_id, rg).await;
        }
        Ok(effects)
    }

    fn focused_command_target(&self, window_id: WindowId) -> CommandTarget {
        CommandTarget {
            window_id,
            buffer_id: self.focused_web_buffer_id(window_id),
        }
    }

    fn resolve_command_target(
        &self,
        caller: Option<WindowId>,
        explicit: Option<BufferId>,
        command: &str,
        args: &[String],
    ) -> Result<CommandTarget, String> {
        if let Some(wid) = caller && !self.windows.contains_key(&wid) {
            return Err(format!("unknown window {}", wid.0));
        }
        let scope = self.commands.get(command).map(|spec| spec.scope);
        if scope.is_none() && !command.starts_with("internal-") {
            return Err(format!("unknown command '{command}'"));
        }
        let fallback = caller.or_else(|| self.windows.keys().next().copied());
        let Some(bid) = explicit else {
            if caller.is_none() && self.windows.len() > 1 && matches!(
                command,
                "delete-current-buffer" | "close-pane" | "close-other-panes" | "quit-client"
                | "internal-delete" | "internal-cancel-download"
            ) {
                return Err(format!("ambiguous target for '{command}' across multiple windows"));
            }
            let target = self.focused_command_target(fallback.ok_or("no attached window")?);
            if (scope == Some(CommandScope::WebBuffer) || command == "delete-current-buffer")
                && target.buffer_id.is_none()
            {
                return Err(format!("'{command}' requires a web buffer"));
            }
            return Ok(target);
        };

        let buffer = self.buffers.get(&bid).ok_or_else(|| format!("unknown buffer {bid}"))?;
        if scope != Some(CommandScope::WebBuffer) && !matches!(
            command,
            "delete-current-buffer" | "set-url" | "paste-url" | "vi-normal-mode" | "toggle-blocker-mode"
        ) {
            return Err(format!("'{command}' does not accept --buffer"));
        }
        if matches!(command, "next-match" | "prev-match")
            && self.last_find.as_ref().is_none_or(|(id, _)| *id != bid)
        {
            return Err(format!("no search in buffer {bid}"));
        }
        // Prompts, clipboard delivery, and waking a sleeping pane all need a
        // specific terminal. A direct buffer mutation can also target a hidden page.
        let needs_focus = match command {
            "set-url" | "set-url-prefill" | "find-in-page" | "find-prev" => args.is_empty(),
            "reload-current-buffer" | "reload-no-cache" => buffer.active_runtime.is_none(),
            "history-forwards-all-query" | "history-all-query" | "follow-hint"
            | "follow-hint-new-buffer" | "copy-hint-url" | "jump-to-heading"
            | "copy-url" | "copy-title" | "set-bookmark" | "toggle-devtools" => true,
            _ => false,
        };
        if buffer.active_runtime.is_none() && (command.starts_with("scroll-") || matches!(
            command, "find-in-page" | "find-prev" | "next-match" | "prev-match" | "jump-to-heading"
            | "follow-hint" | "follow-hint-new-buffer" | "copy-hint-url"
        )) {
            return Err(format!("buffer {bid} is not live"));
        }
        let mut focused = self.windows.keys().copied().filter(|&wid| {
            caller.is_none_or(|id| id == wid) && self.focused_web_buffer_id(wid) == Some(bid)
        });
        let first = focused.next();
        let window_id = if needs_focus {
            if focused.next().is_some() {
                return Err(format!("multiple windows focus buffer {bid}"));
            }
            first.ok_or_else(|| format!("'{command}' requires focus on buffer {bid}"))?
        } else {
            first.or(fallback).ok_or("no attached window")?
        };
        Ok(CommandTarget { window_id, buffer_id: Some(bid) })
    }

    pub async fn run_named_command(
        &mut self,
        window_id: Option<WindowId>,
        buffer_override: Option<BufferId>,
        command: &str,
        args: &[String],
    ) -> Result<(bool, String, Option<serde_json::Value>, Vec<AppEffect>)> {
        if command == "reload-engine" && buffer_override.is_none() {
            return Ok((true, "Requested engine recovery".into(), None, vec![AppEffect::ReloadEngine]));
        }
        let target = match self.resolve_command_target(window_id, buffer_override, command, args) {
            Ok(target) => target,
            Err(message) => return Ok((false, message, None, vec![])),
        };
        let wid = target.window_id;
        if let Some(win) = self.windows.get_mut(&wid) {
            win.echo_message = None;
        }
        let mut effects = self.execute_command_effects(target, command, args).await?;
        if let Some(bid) = buffer_override {
            self.mark_windows_showing_buffer(bid, &mut effects);
        }
        let msg = self
            .windows
            .get(&wid)
            .and_then(|w| w.echo_message.clone())
            .unwrap_or_else(|| format!("executed {command}"));
        Ok((true, msg, None, effects))
    }

    async fn execute_command_effects(
        &mut self,
        target: CommandTarget,
        command: &str,
        args: &[String],
    ) -> Result<Vec<AppEffect>> {
        let CommandTarget { window_id, buffer_id: target_buf_id } = target;
        let mut effects = vec![AppEffect::RenderWindow(window_id)];

        match command {
            "scroll-down" => self.scroll_step(target_buf_id, 0.0, 90.0).await?,
            "scroll-up" => self.scroll_step(target_buf_id, 0.0, -90.0).await?,
            "scroll-left" => self.scroll_step(target_buf_id, -80.0, 0.0).await?,
            "scroll-right" => self.scroll_step(target_buf_id, 80.0, 0.0).await?,
            "scroll-page-down" => self.scroll_step(target_buf_id, 0.0, 420.0).await?,
            "scroll-page-up" => self.scroll_step(target_buf_id, 0.0, -420.0).await?,
            "scroll-to-top" | "scroll-to-bottom" => {
                if let Some(bid) = target_buf_id
                    && let Some(rg) = self.buffers.get(&bid).and_then(|b| b.active_runtime)
                {
                    // The browser clamps large offsets to the current end of the page.
                    let y = if command == "scroll-to-bottom" {
                        f64::from(i32::MAX)
                    } else {
                        0.0
                    };
                    self.engine.scroll_to_y(bid, rg, y).await?;
                }
            }
            "history-backwards" => {
                if let Some(bid) = target_buf_id {
                    self.history_backwards(bid).await?;
                }
            }
            "history-forwards" => {
                if let Some(bid) = target_buf_id {
                    self.history_forwards(bid).await?;
                }
            }
            "history-forwards-all-query" => {
                if let Some(bid) = target_buf_id {
                    self.open_history_query_prompt(window_id, bid, true);
                }
            }
            "history-all-query" => {
                if let Some(bid) = target_buf_id {
                    self.open_history_query_prompt(window_id, bid, false);
                }
            }
            "history-tree" => {
                self.set_pane_target(window_id, PaneTarget::InternalBuffer(InternalBufferKind::HistoryTree));
                self.reconcile_visibility_and_painting().await?;
            }
            "list-buffers" => {
                self.set_pane_target(window_id, PaneTarget::InternalBuffer(InternalBufferKind::Buffers));
                self.reconcile_visibility_and_painting().await?;
            }
            "describe-bindings" => {
                self.set_pane_target(window_id, PaneTarget::InternalBuffer(InternalBufferKind::Bindings));
                self.reconcile_visibility_and_painting().await?;
            }
            "describe-command" | "help" => {
                self.set_pane_target(window_id, PaneTarget::InternalBuffer(InternalBufferKind::Help));
                self.reconcile_visibility_and_painting().await?;
            }
            "list-downloads" => {
                self.set_pane_target(window_id, PaneTarget::InternalBuffer(InternalBufferKind::Downloads));
                self.reconcile_visibility_and_painting().await?;
            }
            "messages" => {
                self.set_pane_target(window_id, PaneTarget::InternalBuffer(InternalBufferKind::Messages));
                self.reconcile_visibility_and_painting().await?;
            }
            "reload-current-buffer" | "reload-no-cache" => {
                if let Some(bid) = target_buf_id {
                    let ignore = command == "reload-no-cache";
                    if let Some(rg) = self.buffers.get(&bid).and_then(|b| b.active_runtime) {
                        self.engine.reload(bid, rg, ignore).await?;
                    } else if let Some(win) = self.windows.get(&window_id) {
                        let pid = win.pane_tree.focused_pane;
                        self.ensure_pane_buffer_awake(window_id, pid).await?;
                    }
                }
            }
            "set-url" | "set-url-new-buffer" | "set-url-prefill" => {
                if let Some(arg_url) = args.first() {
                    let resolved = self.config.resolve_url_or_search(arg_url);
                    if command == "set-url-new-buffer" {
                        let ctx = self.window_context(window_id);
                        let (_, mut eff) = self.open_urls_at(Some(window_id), vec![resolved], ctx).await?;
                        effects.append(&mut eff);
                    } else if let Some(bid) = target_buf_id {
                        self.navigate_buffer(bid, &resolved).await?;
                    } else {
                        let ctx = self.window_context(window_id);
                        let (_, mut eff) = self.open_urls_at(Some(window_id), vec![resolved], ctx).await?;
                        effects.append(&mut eff);
                    }
                } else {
                    let prefill = if command == "set-url-prefill" {
                        target_buf_id
                            .and_then(|id| self.buffers.get(&id))
                            .map(|b| b.url.clone())
                            .unwrap_or_default()
                    } else {
                        String::new()
                    };
                    self.open_set_url_prompt(
                        window_id,
                        command == "set-url-new-buffer",
                        prefill,
                    );
                }
            }
            "new-private-buffer" => {
                let url = args
                    .first()
                    .map(|u| self.config.resolve_url_or_search(u))
                    .unwrap_or_else(|| self.config.general.homepage.clone());
                let ctx = StorageContext::Private {
                    id: uuid::Uuid::new_v4().to_string(),
                };
                let (_, mut eff) = self.open_urls_at(Some(window_id), vec![url], ctx).await?;
                effects.append(&mut eff);
            }
            "follow-hint" | "follow-hint-new-buffer" | "copy-hint-url" => {
                if let Some(bid) = target_buf_id {
                    self.start_hint_prompt(
                        window_id,
                        bid,
                        command == "follow-hint-new-buffer",
                        command == "copy-hint-url",
                        &mut effects,
                    );
                }
            }
            "copy-url" => {
                if let Some(url) = target_buf_id.and_then(|id| self.buffers.get(&id)).map(|b| b.url.clone()) {
                    self.copy_text_effect(window_id, url, &mut effects);
                }
            }
            "copy-title" => {
                if let Some(title) = target_buf_id.and_then(|id| self.buffers.get(&id)).map(|b| b.title.clone()) {
                    self.copy_text_effect(window_id, title, &mut effects);
                }
            }
            "paste-url" | "paste-url-new-buffer" => {
                let text = self.read_clipboard();
                if !text.trim().is_empty() {
                    let resolved = self.config.resolve_url_or_search(&text);
                    if command == "paste-url-new-buffer" {
                        let ctx = self.window_context(window_id);
                        let (_, mut eff) = self.open_urls_at(Some(window_id), vec![resolved], ctx).await?;
                        effects.append(&mut eff);
                    } else if let Some(bid) = target_buf_id {
                        self.navigate_buffer(bid, &resolved).await?;
                    } else {
                        let ctx = self.window_context(window_id);
                        let (_, mut eff) = self.open_urls_at(Some(window_id), vec![resolved], ctx).await?;
                        effects.append(&mut eff);
                    }
                }
            }
            "find-in-page" | "find-prev" => {
                if let Some(bid) = target_buf_id {
                    let forward = command == "find-in-page";
                    if let Some(q) = args.first()
                        && let Some(rg) = self.buffers.get(&bid).and_then(|b| b.active_runtime)
                    {
                        self.last_find = Some((bid, q.clone()));
                        self.engine
                            .find_in_page(
                                bid,
                                rg,
                                FindQuery {
                                    text: q.clone(),
                                    forward,
                                    match_case: false,
                                    find_next: true,
                                    stop: false,
                                },
                            )
                            .await?;
                    } else {
                        let session = PromptSession::new(
                            PromptKind::FindInPage {
                                buffer_id: bid,
                                forward,
                            },
                            if forward { "Find" } else { "Find Backwards" },
                            "",
                            vec![],
                            PromptActionKind::FindInPage,
                            vec![],
                        );
                        self.install_prompt(window_id, session);
                    }
                }
            }
            "next-match" | "prev-match" => {
                if let Some((bid, q)) = self.last_find.clone()
                    && target_buf_id == Some(bid)
                    && let Some(rg) = self.buffers.get(&bid).and_then(|b| b.active_runtime)
                {
                    self.engine
                        .find_in_page(
                            bid,
                            rg,
                            FindQuery {
                                text: q,
                                forward: command == "next-match",
                                match_case: false,
                                find_next: true,
                                stop: false,
                            },
                        )
                        .await?;
                }
            }
            "jump-to-heading" => {
                if let Some(bid) = target_buf_id
                    && let Some(rg) = self.buffers.get(&bid).and_then(|b| b.active_runtime)
                {
                    let headings = self.engine.query_headings(bid, rg).await?;
                    let cands = headings
                        .into_iter()
                        .enumerate()
                        .map(|(i, h)| PromptCandidate {
                            id: format!("h_{i}"),
                            primary: format!("{} {}", "#".repeat(h.level.max(1) as usize), h.text),
                            secondary: h.id,
                            source_label: "Heading".to_string(),
                            hint_code: None,
                            payload: serde_json::json!({ "y_px": h.y_px }),
                        })
                        .collect();
                    let session = PromptSession::new(
                        PromptKind::JumpToHeading { buffer_id: bid },
                        "Jump to Heading",
                        "",
                        cands,
                        PromptActionKind::JumpToHeading,
                        vec![],
                    );
                    self.install_prompt(window_id, session);
                }
            }
            "switch-buffer" => self.open_switch_buffer_prompt(window_id),
            "execute-command" => self.open_execute_command_prompt(window_id),
            "delete-current-buffer" => {
                if let Some(bid) = target_buf_id {
                    self.delete_buffer(bid).await?;
                    self.buffer_list_changed(&mut effects);
                } else if let Some(fallback) = self
                    .windows
                    .get(&window_id)
                    .and_then(|w| w.last_focused_web_buffer)
                    .or_else(|| self.buffers.keys().next().copied())
                {
                    self.focus_buffer_in_window(window_id, fallback).await?;
                }
            }
            "reopen-last-buffer" => {
                if let Some(rec) = self.closed_stack.pop() {
                    let id = self.alloc_buffer_id();
                    let buf = WebBuffer::from_restored(
                        id,
                        rec.context,
                        rec.history,
                        rec.modes,
                        rec.is_pinned,
                        Utc::now().timestamp(),
                        self.default_input_mode(),
                    );
                    self.buffers.insert(id, buf);
                    self.focus_buffer_in_window(window_id, id).await?;
                    self.buffer_list_changed(&mut effects);
                } else {
                    self.set_echo(window_id, "No recently closed buffer");
                }
            }
            "previous-buffer" | "next-buffer" => {
                if let Some(bid) = target_buf_id {
                    let ids: Vec<BufferId> = self.buffers.keys().copied().collect();
                    if let Some(pos) = ids.iter().position(|x| *x == bid)
                        && ids.len() > 1
                    {
                        let next_pos = if command == "next-buffer" {
                            (pos + 1) % ids.len()
                        } else {
                            pos.checked_sub(1).unwrap_or(ids.len() - 1)
                        };
                        self.focus_buffer_in_window(window_id, ids[next_pos]).await?;
                    }
                }
            }
            "set-bookmark" => {
                if let Some(bid) = target_buf_id
                    && let Some(buf) = self.buffers.get(&bid)
                {
                    let session = PromptSession::new(
                        PromptKind::SetBookmark {
                            buffer_id: bid,
                            url: buf.url.clone(),
                            title: buf.title.clone(),
                        },
                        "Bookmark Tags",
                        "",
                        vec![],
                        PromptActionKind::SaveBookmark,
                        vec![],
                    );
                    self.install_prompt(window_id, session);
                }
            }
            "open-bookmark" | "delete-bookmark" => {
                let profile = self.active_profile_id(window_id);
                let bms = self.sqlite.list_bookmarks(&profile)?;
                let cands: Vec<PromptCandidate> = bms
                    .into_iter()
                    .map(|b| PromptCandidate {
                        id: format!("bm_{}", b.id),
                        primary: if b.title.is_empty() {
                            b.url.clone()
                        } else {
                            b.title
                        },
                        secondary: format!("{}  [{}]", b.url, b.tags),
                        source_label: "Bookmark".to_string(),
                        hint_code: None,
                        payload: serde_json::json!({ "url": b.url }),
                    })
                    .collect();
                let is_delete = command == "delete-bookmark";
                let session = PromptSession::new(
                    if is_delete {
                        PromptKind::DeleteBookmark
                    } else {
                        PromptKind::OpenBookmark
                    },
                    if is_delete {
                        "Delete Bookmark"
                    } else {
                        "Open Bookmark"
                    },
                    "",
                    cands,
                    if is_delete {
                        PromptActionKind::DeleteBookmark
                    } else {
                        PromptActionKind::OpenBookmark
                    },
                    vec![
                        PromptActionEntry {
                            kind: PromptActionKind::OpenNewBuffer { background: false },
                            label: "Open in New Buffer".to_string(),
                        },
                        PromptActionEntry {
                            kind: PromptActionKind::CopyUrl,
                            label: "Copy URL".to_string(),
                        },
                    ],
                );
                self.install_prompt(window_id, session);
            }
            "vi-normal-mode" => {
                if let Some(bid) = target_buf_id
                    && let Some(buf) = self.buffers.get_mut(&bid)
                {
                    buf.input_mode = InputMode::Normal;
                }
            }
            "vi-insert-mode" => {
                if let Some(bid) = target_buf_id
                    && let Some(buf) = self.buffers.get_mut(&bid)
                {
                    buf.input_mode = InputMode::Insert;
                }
            }
            "passthrough-mode" => {
                if let Some(bid) = target_buf_id
                    && let Some(buf) = self.buffers.get_mut(&bid)
                {
                    buf.input_mode = InputMode::Passthrough;
                }
            }
            "zoom-in" | "zoom-out" | "zoom-reset" => {
                if let Some(bid) = target_buf_id
                    && let Some(buf) = self.buffers.get_mut(&bid)
                {
                    buf.zoom = match command {
                        "zoom-in" => (buf.zoom + 0.1).min(3.0),
                        "zoom-out" => (buf.zoom - 0.1).max(0.3),
                        _ => 1.0,
                    };
                    let z = buf.zoom;
                    if let Some(rg) = buf.active_runtime {
                        self.engine.set_zoom(bid, rg, z).await?;
                    }
                    self.set_echo(window_id, format!("Zoom {:.0}%", z * 100.0));
                }
            }
            "toggle-mouse-mode" => {
                if let Some(win) = self.windows.get_mut(&window_id) {
                    win.mouse_enabled = !win.mouse_enabled;
                    let enabled = win.mouse_enabled;
                    win.echo_message = Some(format!(
                        "Mouse capture {}",
                        if enabled { "enabled" } else { "disabled" }
                    ));
                    effects.push(AppEffect::SetMouseCapture { window_id, enabled });
                }
            }
            "toggle-devtools" => {
                let existing_devtools = self.windows.get(&window_id).and_then(|w| {
                    w.pane_tree.root.leaves().into_iter().find_map(|l| {
                        if let PaneTarget::WebBuffer(bid) = l.target
                            && self.buffers.get(&bid).is_some_and(|b| b.is_devtools)
                        {
                            Some((l.id, bid))
                        } else {
                            None
                        }
                    })
                });
                if let Some((dev_pane_id, dev_bid)) = existing_devtools {
                    let closed_pane = if let Some(w) = self.windows.get_mut(&window_id) {
                        if w.pane_tree.root.leaf_count() > 1 {
                            w.pane_tree.focused_pane = dev_pane_id;
                            w.pane_tree.close_focused()
                        } else {
                            false
                        }
                    } else {
                        false
                    };
                    if closed_pane {
                        self.viewport_owners.remove_pane(window_id, dev_pane_id);
                    }
                    self.delete_buffer(dev_bid).await?;
                    self.recompute_window_layout(window_id);
                    if let Some(w) = self.windows.get(&window_id) {
                        let next_pid = w.pane_tree.focused_pane;
                        if let PaneTarget::WebBuffer(bid) = w.pane_tree.focused_leaf().target {
                            if let Some(win) = self.windows.get_mut(&window_id) {
                                win.last_focused_web_buffer = Some(bid);
                            }
                            self.viewport_owners.set_owner(bid, window_id, next_pid);
                        }
                        self.ensure_pane_buffer_awake(window_id, next_pid).await?;
                    }
                    self.reconcile_visibility_and_painting().await?;
                } else if let Some(bid) = target_buf_id
                    && let Some(buf) = self.buffers.get(&bid)
                {
                    let target_url = buf.url.clone();
                    let targets = self.engine.list_devtools_targets().await?;
                    if let Some(dev_url) = targets
                        .iter()
                        .find(|t| t.url == target_url)
                        .or_else(|| targets.first())
                        .and_then(|t| t.devtools_frontend_url.clone())
                    {
                        let ctx = self.window_context(window_id);
                        let dev_bid = self.create_buffer_record(ctx, dev_url);
                        if let Some(dbuf) = self.buffers.get_mut(&dev_bid) {
                            dbuf.is_devtools = true;
                            dbuf.modes.clear();
                        }
                        self.split_window_with_target(
                            window_id,
                            SplitAxis::Vertical,
                            PaneTarget::WebBuffer(dev_bid),
                        )
                        .await?;
                    } else {
                        self.set_echo(window_id, "No DevTools target available");
                    }
                }
            }
            "split-vertical" | "split-horizontal" => {
                let axis = if command == "split-vertical" {
                    SplitAxis::Horizontal
                } else {
                    SplitAxis::Vertical
                };
                let current_target = self
                    .windows
                    .get(&window_id)
                    .map(|w| w.pane_tree.focused_leaf().target.clone());
                if let Some(target) = current_target {
                    self.split_window_with_target(window_id, axis, target).await?;
                }
            }
            "focus-pane-left" | "focus-pane-down" | "focus-pane-up" | "focus-pane-right" => {
                let dir = match command {
                    "focus-pane-left" => Direction::Left,
                    "focus-pane-down" => Direction::Down,
                    "focus-pane-up" => Direction::Up,
                    _ => Direction::Right,
                };
                let new_focus = self
                    .windows
                    .get_mut(&window_id)
                    .and_then(|w| w.pane_tree.focus_direction(dir));
                if let Some(pid) = new_focus {
                    self.recompute_window_layout(window_id);
                    if let Some(PaneTarget::WebBuffer(bid)) = self
                        .windows
                        .get(&window_id)
                        .and_then(|w| w.pane_tree.root.find_leaf(pid).map(|l| l.target.clone()))
                    {
                        if let Some(w) = self.windows.get_mut(&window_id) {
                            w.last_focused_web_buffer = Some(bid);
                        }
                        self.viewport_owners.set_owner(bid, window_id, pid);
                    }
                    self.ensure_pane_buffer_awake(window_id, pid).await?;
                    self.reconcile_visibility_and_painting().await?;
                }
            }
            "focus-next-pane" => {
                let new_focus = self
                    .windows
                    .get_mut(&window_id)
                    .and_then(|w| w.pane_tree.focus_next());
                if let Some(pid) = new_focus {
                    self.recompute_window_layout(window_id);
                    if let Some(PaneTarget::WebBuffer(bid)) = self
                        .windows
                        .get(&window_id)
                        .and_then(|w| w.pane_tree.root.find_leaf(pid).map(|l| l.target.clone()))
                    {
                        if let Some(w) = self.windows.get_mut(&window_id) {
                            w.last_focused_web_buffer = Some(bid);
                        }
                        self.viewport_owners.set_owner(bid, window_id, pid);
                    }
                    self.ensure_pane_buffer_awake(window_id, pid).await?;
                    self.reconcile_visibility_and_painting().await?;
                }
            }
            "close-pane" => {
                let closed_pane = self.windows.get(&window_id).map(|w| w.pane_tree.focused_pane);
                if let Some(pid) = closed_pane
                    && let Some(w) = self.windows.get_mut(&window_id)
                    && w.pane_tree.close_focused()
                {
                    self.viewport_owners.remove_pane(window_id, pid);
                    self.recompute_window_layout(window_id);
                    let next_pid = self.windows[&window_id].pane_tree.focused_pane;
                    let next_target = self.windows[&window_id].pane_tree.focused_leaf().target.clone();
                    if let PaneTarget::WebBuffer(bid) = next_target {
                        if let Some(w) = self.windows.get_mut(&window_id) {
                            w.last_focused_web_buffer = Some(bid);
                        }
                        self.viewport_owners.set_owner(bid, window_id, next_pid);
                    }
                    self.ensure_pane_buffer_awake(window_id, next_pid).await?;
                    self.reconcile_visibility_and_painting().await?;
                }
            }
            "close-other-panes" => {
                let closed_panes: Vec<PaneId> = self
                    .windows
                    .get(&window_id)
                    .map(|w| {
                        let keep = w.pane_tree.focused_pane;
                        w.pane_tree
                            .root
                            .leaves()
                            .into_iter()
                            .filter_map(|l| (l.id != keep).then_some(l.id))
                            .collect()
                    })
                    .unwrap_or_default();
                if let Some(w) = self.windows.get_mut(&window_id)
                    && w.pane_tree.close_other_panes()
                {
                    for pid in closed_panes {
                        self.viewport_owners.remove_pane(window_id, pid);
                    }
                    self.recompute_window_layout(window_id);
                    let pid = self.windows[&window_id].pane_tree.focused_pane;
                    let next_target = self.windows[&window_id].pane_tree.focused_leaf().target.clone();
                    if let PaneTarget::WebBuffer(bid) = next_target {
                        if let Some(w) = self.windows.get_mut(&window_id) {
                            w.last_focused_web_buffer = Some(bid);
                        }
                        self.viewport_owners.set_owner(bid, window_id, pid);
                    }
                    self.ensure_pane_buffer_awake(window_id, pid).await?;
                    self.reconcile_visibility_and_painting().await?;
                }
            }
            "balance-panes" => {
                if let Some(w) = self.windows.get_mut(&window_id) {
                    w.pane_tree.balance();
                }
                self.recompute_window_layout(window_id);
                self.reconcile_visibility_and_painting().await?;
            }
            "toggle-mode" => {
                if let Some(mode_name) = args.first()
                    && let Some(bid) = target_buf_id
                {
                    self.toggle_buffer_mode(window_id, bid, mode_name).await?;
                }
            }
            "toggle-blocker-mode" => {
                if let Some(bid) = target_buf_id {
                    self.toggle_buffer_mode(window_id, bid, "blocker-mode").await?;
                }
            }
            "toggle-dark-mode" => {
                if let Some(bid) = target_buf_id {
                    self.toggle_buffer_mode(window_id, bid, "dark-mode").await?;
                }
            }
            "toggle-no-script-mode" => {
                if let Some(bid) = target_buf_id {
                    self.toggle_buffer_mode(window_id, bid, "no-script-mode").await?;
                }
            }
            "toggle-reader-mode" => {
                if let Some(bid) = target_buf_id {
                    self.toggle_buffer_mode(window_id, bid, "reader-mode").await?;
                }
            }
            "reload-engine" => effects.push(AppEffect::ReloadEngine),
            "update-blocklists" => {
                let count = self.sync_blocklists().await?;
                self.set_echo(window_id, format!("Updated blocklists ({count} rules)"));
            }
            "reload-config" => {
                let bundle = Config::load_bundle(&self.config_dir)?;
                self.config = bundle.config;
                self.user_scripts = bundle.user_scripts;
                self.user_styles = bundle.user_styles;
                self.auto_mode = AutoModeMatcher::new(bundle.auto_rules);
                let mut km = KeymapManager::new(self.config.keymap.scheme);
                let _ = km.apply_overrides(
                    &self.config.keymap.normal,
                    &self.config.keymap.insert,
                    &self.config.keymap.emacs,
                );
                self.keymaps = km;
                self.set_echo(window_id, "Reloaded config.toml, scripts, and styles");
            }
            "reconnect-ssh" => {
                effects.push(AppEffect::ReconnectSsh { window_id });
            }
            "internal-next-line" => self.move_internal_selection(window_id, 1),
            "internal-prev-line" => self.move_internal_selection(window_id, -1),
            "internal-page-down" => self.move_internal_selection(window_id, 12),
            "internal-page-up" => self.move_internal_selection(window_id, -12),
            "internal-top" => {
                if let Some(win) = self.windows.get_mut(&window_id) {
                    let leaf = win.pane_tree.focused_leaf_mut();
                    leaf.internal_selected = 0;
                    leaf.internal_scroll = 0;
                }
            }
            "internal-bottom" => self.move_internal_selection(window_id, 10_000),
            "internal-activate" | "internal-delete" | "internal-yank"
            | "internal-toggle-suspend" | "internal-cancel-download" | "internal-retry-download" => {
                self.activate_internal_row(window_id, command, &mut effects).await?;
            }
            "quit-client" => {
                self.detach_window(window_id).await?;
                effects.push(AppEffect::ClientDetached(window_id));
            }
            "quit" => {
                effects.push(AppEffect::SaveSession);
                effects.push(AppEffect::ShutdownDaemon);
            }
            _ => {}
        }

        Ok(effects)
    }

    async fn toggle_buffer_mode(
        &mut self,
        window_id: WindowId,
        buffer_id: BufferId,
        mode_name: &str,
    ) -> Result<()> {
        if self.modes.get(mode_name).is_none() {
            self.set_echo(window_id, format!("Unknown mode: {mode_name}"));
            return Ok(());
        }
        let (enabled, runtime_gen, prev_css_key) = {
            let Some(buf) = self.buffers.get_mut(&buffer_id) else {
                return Ok(());
            };
            buf.auto_enabled_modes.retain(|m| m != mode_name);
            buf.auto_disabled_modes.retain(|m| m != mode_name);
            let enabled = if buf.has_mode(mode_name) {
                buf.disable_mode(mode_name);
                false
            } else {
                buf.enable_mode(mode_name);
                true
            };
            let key = buf.css_keys.remove(mode_name);
            (enabled, buf.active_runtime, key)
        };

        self.hooks.emit(&HookEvent::ModeToggled {
            buffer_id,
            mode: mode_name.to_string(),
            enabled,
        });

        match mode_name {
            "blocker-mode" => {
                if let Some(rg) = runtime_gen {
                    self.engine.set_blocker_enabled(buffer_id, rg, enabled).await?;
                }
            }
            "no-script-mode" => {
                if let Some(rg) = runtime_gen {
                    self.engine.set_no_script(buffer_id, rg, enabled).await?;
                }
            }
            "dark-mode" => {
                if let Some(rg) = runtime_gen {
                    if enabled {
                        let key = self
                            .engine
                            .insert_css(buffer_id, rg, DEFAULT_DARK_MODE_CSS)
                            .await?;
                        if let Some(buf) = self.buffers.get_mut(&buffer_id) {
                            buf.css_keys.insert(mode_name.to_string(), key);
                        }
                    } else if let Some(k) = prev_css_key {
                        let _ = self.engine.remove_css(buffer_id, rg, &k).await;
                    }
                }
            }
            "reader-mode" => {
                if let Some(rg) = runtime_gen {
                    if enabled {
                        let origin_url = self.buffers.get(&buffer_id).and_then(|b| {
                            if b.url.starts_with("data:text/html") {
                                b.reader_origin_url.clone()
                            } else {
                                Some(b.url.clone())
                            }
                        });
                        let content = self.engine.extract_reader(buffer_id, rg).await?;
                        let title_esc = html_escape(&content.title);
                        let byline_esc = html_escape(&content.byline);
                        let reader_html = format!(
                            "data:text/html;charset=utf-8,{}",
                            urlencoding_minimal(&format!(
                                "<!doctype html><html><head><meta charset='utf-8'><title>Reader: {title_esc}</title></head><body style='max-width:72ch;margin:2rem auto;font:18px/1.6 Georgia,serif;padding:0 1rem;background:#161616;color:#e4e4e4'><h1>{title_esc}</h1><p><em>{byline_esc}</em></p>{}</body></html>",
                                content.html
                            ))
                        );
                        if let Some(buf) = self.buffers.get_mut(&buffer_id) {
                            buf.reader_origin_url = origin_url;
                        }
                        self.engine.navigate(buffer_id, rg, &reader_html).await?;
                    } else {
                        let orig = self
                            .buffers
                            .get_mut(&buffer_id)
                            .and_then(|b| {
                                b.reader_origin_url
                                    .take()
                                    .or_else(|| Some(b.history.current().url.clone()))
                            })
                            .unwrap_or_default();
                        if !orig.is_empty() {
                            self.engine.navigate(buffer_id, rg, &orig).await?;
                        }
                    }
                }
            }
            _ => {}
        }

        self.set_echo(
            window_id,
            format!(
                "{mode_name} {}",
                if enabled { "enabled" } else { "disabled" }
            ),
        );
        Ok(())
    }

    async fn split_window_with_target(
        &mut self,
        window_id: WindowId,
        axis: SplitAxis,
        target: PaneTarget,
    ) -> Result<()> {
        let new_pane_id = self.alloc_pane_id();
        let Some(win) = self.windows.get_mut(&window_id) else {
            return Ok(());
        };
        if !win.pane_tree.split(axis, new_pane_id, target.clone()) {
            return Ok(());
        }
        let prompt_rows = win.prompt.as_ref().map_or(0, PromptSession::desired_rows);
        win.pane_tree
            .compute_layout(win.cols, win.rows, win.cell_w, win.cell_h, prompt_rows);

        if let PaneTarget::WebBuffer(bid) = target {
            win.last_focused_web_buffer = Some(bid);
            self.viewport_owners.set_owner(bid, window_id, new_pane_id);
        }

        self.ensure_pane_buffer_awake(window_id, new_pane_id).await?;
        self.reconcile_visibility_and_painting().await
    }

    async fn navigate_buffer(&mut self, buffer_id: BufferId, url: &str) -> Result<()> {
        let now = Utc::now().timestamp();
        let Some(buf) = self.buffers.get_mut(&buffer_id) else {
            return Ok(());
        };
        buf.url = url.to_string();
        buf.last_active_at = now;
        if let Some(rg) = buf.active_runtime {
            self.engine.navigate(buffer_id, rg, url).await?;
        }
        Ok(())
    }

    async fn history_backwards(&mut self, buffer_id: BufferId) -> Result<()> {
        let (target_url, runtime_gen) = {
            let Some(buf) = self.buffers.get_mut(&buffer_id) else {
                return Ok(());
            };
            let Some(node) = buf.history.back() else {
                return Ok(());
            };
            let url = node.url.clone();
            let title = if node.title.is_empty() {
                url.clone()
            } else {
                node.title.clone()
            };
            buf.url = url.clone();
            buf.title = title;
            (url, buf.active_runtime)
        };
        if let Some(rg) = runtime_gen {
            self.engine.navigate(buffer_id, rg, &target_url).await?;
        }
        Ok(())
    }

    async fn history_forwards(&mut self, buffer_id: BufferId) -> Result<()> {
        let (target_url, runtime_gen) = {
            let Some(buf) = self.buffers.get_mut(&buffer_id) else {
                return Ok(());
            };
            let Some(node) = buf.history.forward() else {
                return Ok(());
            };
            let url = node.url.clone();
            let title = if node.title.is_empty() {
                url.clone()
            } else {
                node.title.clone()
            };
            buf.url = url.clone();
            buf.title = title;
            (url, buf.active_runtime)
        };
        if let Some(rg) = runtime_gen {
            self.engine.navigate(buffer_id, rg, &target_url).await?;
        }
        Ok(())
    }

    async fn jump_to_history_node(
        &mut self,
        buffer_id: BufferId,
        node_id: HistoryNodeId,
    ) -> Result<()> {
        let (target_url, runtime_gen) = {
            let Some(buf) = self.buffers.get_mut(&buffer_id) else {
                return Ok(());
            };
            let Some(node) = buf.history.jump_to(node_id) else {
                return Ok(());
            };
            let url = node.url.clone();
            let title = if node.title.is_empty() {
                url.clone()
            } else {
                node.title.clone()
            };
            buf.url = url.clone();
            buf.title = title;
            (url, buf.active_runtime)
        };
        if let Some(rg) = runtime_gen {
            self.engine.navigate(buffer_id, rg, &target_url).await?;
        }
        Ok(())
    }

    pub fn take_released_ssh_partitions(&mut self) -> Vec<String> {
        std::mem::take(&mut self.released_ssh_partitions)
    }

    pub async fn delete_buffer(&mut self, buffer_id: BufferId) -> Result<()> {
        let Some(buf) = self.buffers.get(&buffer_id) else {
            return Ok(());
        };
        let context = buf.context.clone();
        let final_owner = context.is_ephemeral() && self.buffers.values()
            .all(|other| other.id == buffer_id || other.context != context);
        self.suspend_buffer(buffer_id).await?;
        if final_owner {
            self.engine.release_partition(&context.partition_name()).await?;
            if matches!(context, StorageContext::Ssh { .. }) {
                self.released_ssh_partitions.push(context.partition_name());
            }
        }
        let buf = self.buffers.remove(&buffer_id).unwrap();
        if !buf.context.is_ephemeral() && !buf.is_devtools {
            self.closed_stack.push(ClosedBufferRecord {
                context: buf.context.clone(),
                history: buf.history.clone(),
                modes: buf.modes.clone(),
                is_pinned: buf.is_pinned,
            });
        }
        self.viewport_owners.remove_buffer(buffer_id);
        self.applied_viewports.remove(&buffer_id);

        // Reassign any panes that were showing the deleted buffer.
        let mut panes_to_wake = Vec::new();
        for (&wid, win) in &mut self.windows {
            let replacement = self.buffers.values().find(|b| b.context == win.default_context).map(|b| b.id);
            if win.last_focused_web_buffer == Some(buffer_id) {
                win.last_focused_web_buffer = replacement;
            }
            let leaf_ids: Vec<(PaneId, bool)> = win
                .pane_tree
                .root
                .leaves()
                .into_iter()
                .map(|l| (l.id, l.target == PaneTarget::WebBuffer(buffer_id)))
                .collect();
            for (pid, matched) in leaf_ids {
                if !matched {
                    continue;
                }
                if let Some(leaf) = win.pane_tree.root.find_leaf_mut(pid) {
                    if let Some(next_id) = replacement {
                        leaf.target = PaneTarget::WebBuffer(next_id);
                        panes_to_wake.push((wid, pid));
                    } else {
                        leaf.target = PaneTarget::InternalBuffer(InternalBufferKind::Buffers);
                    }
                }
            }
        }
        for (wid, pid) in panes_to_wake {
            let _ = self.ensure_pane_buffer_awake(wid, pid).await;
        }
        self.reconcile_visibility_and_painting().await
    }

    pub async fn suspend_buffer(&mut self, buffer_id: BufferId) -> Result<()> {
        if let Some(rg) = self.buffers.get(&buffer_id).and_then(|b| b.active_runtime) {
            self.cancel_page_requests(None, Some((buffer_id, rg)), true).await;
        }
        let Some(buf) = self.buffers.get_mut(&buffer_id) else {
            return Ok(());
        };
        if let Some(rg) = buf.active_runtime {
            self.engine.destroy_runtime(buffer_id, rg).await?;
            buf.suspend();
        }
        Ok(())
    }

    /// Idle/memory-pressure tab sleeper protecting audible/media/dirty-form tabs.
    pub async fn run_idle_sleep_sweep(&mut self, now_ts: i64) -> Result<usize> {
        let sleep_after = self.config.general.sleep_after_seconds as i64;
        if sleep_after == 0 {
            return Ok(0);
        }
        let mut visible = std::collections::HashSet::new();
        for win in self.windows.values() {
            for leaf in win.pane_tree.root.leaves() {
                if let PaneTarget::WebBuffer(bid) = leaf.target {
                    visible.insert(bid);
                }
            }
        }
        let candidates: Vec<(BufferId, RuntimeGen)> = self
            .buffers
            .iter()
            .filter_map(|(&id, b)| {
                if visible.contains(&id) || b.is_pinned || b.is_devtools {
                    return None;
                }
                let rg = b.active_runtime?;
                if now_ts - b.last_active_at >= sleep_after {
                    Some((id, rg))
                } else {
                    None
                }
            })
            .collect();

        let mut slept = 0usize;
        for (id, rg) in candidates {
            if let Ok(readiness) = self.engine.query_sleep_readiness(id, rg).await
                && readiness.safe_to_sleep
                && !readiness.audible
                && !readiness.media_capture
                && !readiness.dirty_form
            {
                self.suspend_buffer(id).await?;
                slept += 1;
            }
        }
        Ok(slept)
    }

    /// Processes an asynchronous event emitted by `sunami-engine`, enforcing `runtime_gen`.
    pub async fn handle_engine_event(&mut self, event: EngineEvent) -> Result<Vec<AppEffect>> {
        let mut effects = Vec::new();
        match event {
            EngineEvent::FrameReady {
                buffer_id,
                runtime_gen,
                shm_name,
                byte_len,
                width_px,
                height_px,
                seq,
                dirty_rect,
            } => {
                let Some(buf) = self.buffers.get_mut(&buffer_id) else {
                    return Ok(effects);
                };
                if !buf.accept_event(runtime_gen) {
                    return Ok(effects);
                }
                if dirty_rect.is_none() {
                    buf.last_frame = Some(FrameMeta {
                        runtime_gen,
                        shm_name: shm_name.clone(),
                        byte_len,
                        width_px,
                        height_px,
                        seq,
                    });
                }
                let windows = self.windows.iter().filter_map(|(&wid, win)|
                    win.pane_tree.root.leaves().iter().any(|leaf|
                        leaf.target == PaneTarget::WebBuffer(buffer_id)).then_some(wid)).collect();
                effects.push(AppEffect::BroadcastFrame { windows, buffer_id, runtime_gen,
                    shm_name, byte_len, width_px, height_px, seq, dirty_rect });

            }
            EngineEvent::NavigationCommitted {
                buffer_id,
                runtime_gen,
                url,
                is_in_page,
            } => {
                self.invalidate_hints(buffer_id, runtime_gen);
                if !is_in_page {
                    effects.extend(
                        self.cancel_page_requests(None, Some((buffer_id, runtime_gen)), true)
                            .await,
                    );
                }
                if self.buffers.get(&buffer_id).is_some_and(|b| {
                    b.accept_event(runtime_gen)
                        && b.has_mode("reader-mode")
                        && url.starts_with("data:text/html")
                }) {
                    self.mark_windows_showing_buffer(buffer_id, &mut effects);
                    return Ok(effects);
                }
                let now = Utc::now().timestamp();
                let (context, visit_title, parent_node_id, old_modes) = {
                    let Some(buf) = self.buffers.get_mut(&buffer_id) else {
                        return Ok(effects);
                    };
                    if !buf.accept_event(runtime_gen) {
                        return Ok(effects);
                    }
                    if !is_in_page
                        && buf.has_mode("reader-mode")
                        && !url.starts_with("data:text/html")
                    {
                        buf.disable_mode("reader-mode");
                        buf.reader_origin_url = None;
                    }
                    let parent = buf.history.current_id().0 as i64;
                    let navigating_new_url = buf.history.current().url != url;
                    buf.url = url.clone();
                    if navigating_new_url {
                        buf.title = url.clone();
                    }
                    let cur_title = if navigating_new_url {
                        String::new()
                    } else {
                        buf.title.clone()
                    };
                    buf.history.visit(&url, &cur_title, now);
                    (buf.context.clone(), cur_title, Some(parent), buf.modes.clone())
                };

                let _ = self.sqlite.record_visit(
                    &context,
                    &buffer_id.0.to_string(),
                    parent_node_id,
                    &url,
                    &visit_title,
                    now,
                );
                self.hooks.emit(&HookEvent::NavigationCommitted {
                    buffer_id,
                    url: url.clone(),
                });

                // Evaluate auto-mode rules on non-devtools pages while preserving manual mode toggles.
                if !self.buffers.get(&buffer_id).is_some_and(|b| b.is_devtools) {
                    let (rule_enable, rule_disable) = self.auto_mode.matching_diffs(&url);
                    let desired = {
                        let buf = self.buffers.get_mut(&buffer_id).unwrap();
                        for m in std::mem::take(&mut buf.auto_enabled_modes) {
                            buf.disable_mode(&m);
                        }
                        for m in std::mem::take(&mut buf.auto_disabled_modes) {
                            buf.enable_mode(&m);
                        }
                        for m in rule_enable {
                            if buf.enable_mode(m.clone()) {
                                buf.auto_enabled_modes.push(m);
                            }
                        }
                        for m in rule_disable {
                            if buf.disable_mode(&m) {
                                buf.auto_disabled_modes.push(m);
                            }
                        }
                        buf.modes.clone()
                    };
                    if desired != old_modes
                        || (!is_in_page && desired.iter().any(|m| m == "dark-mode"))
                    {
                        self.apply_mode_set(
                            buffer_id,
                            runtime_gen,
                            old_modes,
                            desired,
                            is_in_page,
                        )
                        .await?;
                    }
                }

                // Run matching UserScripts & UserStyles.
                for script in &self.user_scripts {
                    if script.run_at == UserScriptRunAt::DocumentStart && script.matches_url(&url) {
                        let _ = self.engine.execute_script(buffer_id, runtime_gen, &script.code).await;
                    }
                }
                for style in &self.user_styles {
                    let _ = self.engine.insert_css(buffer_id, runtime_gen, &style.css).await;
                }

                self.mark_windows_showing_buffer(buffer_id, &mut effects);
                effects.push(AppEffect::SaveSession);
            }
            EngineEvent::LoadStateChanged {
                buffer_id,
                runtime_gen,
                loading,
                progress,
                error,
            } => {
                let mut loaded_url = None;
                if let Some(buf) = self.buffers.get_mut(&buffer_id) {
                    if !buf.accept_event(runtime_gen) {
                        return Ok(effects);
                    }
                    buf.loading = loading;
                    buf.progress = progress;
                    if !loading && error.is_none() {
                        buf.mark_live(runtime_gen);
                        loaded_url = Some(buf.url.clone());
                    }
                }
                if let Some(url) = loaded_url {
                    for script in &self.user_scripts {
                        if script.run_at == UserScriptRunAt::DocumentEnd
                            && script.matches_url(&url)
                        {
                            let _ = self
                                .engine
                                .execute_script(buffer_id, runtime_gen, &script.code)
                                .await;
                        }
                    }
                }
                if let Some(err) = error {
                    self.push_message(format!("Load error on buffer #{}: {err}", buffer_id.0));
                }
                self.mark_windows_showing_buffer(buffer_id, &mut effects);
            }
            EngineEvent::TitleUpdated {
                buffer_id,
                runtime_gen,
                title,
            } => {
                let Some(buf) = self.buffers.get_mut(&buffer_id) else {
                    return Ok(effects);
                };
                if !buf.accept_event(runtime_gen) {
                    return Ok(effects);
                }
                buf.title = title.clone();
                if !buf.has_mode("reader-mode") {
                    buf.history.update_current_title(&title);
                    let ctx = buf.context.clone();
                    let url = buf.url.clone();
                    let _ = self.sqlite.update_visit_title(&ctx, &url, &title);
                }
                self.mark_windows_showing_buffer(buffer_id, &mut effects);
            }
            EngineEvent::OpenPopupRequested {
                parent_buffer_id, runtime_gen, popup_id, url, disposition, ..
            } => {
                let parent = self.buffers.get(&parent_buffer_id).filter(|b| b.accept_event(runtime_gen));
                let Some(parent) = parent else {
                    if let Some(id) = popup_id {
                        self.engine.adopt_popup(id, None, runtime_gen).await?;
                    }
                    return Ok(effects);
                };
                let ctx = parent.context.clone();
                let background = (popup_id.is_none() && disposition == "background-tab")
                    || (self.config.general.open_popup_in_background
                        && matches!(disposition.as_str(), "background-tab" | "foreground-tab"));
                if let Some(id) = popup_id {
                    let child = self.create_buffer_record(ctx, url);
                    let generation = self.buffers.get_mut(&child).unwrap().begin_load();
                    if self.engine.adopt_popup(id, Some(child), generation).await.is_err() {
                        self.buffers.remove(&child);
                        return Ok(effects);
                    }
                    if !background && let Some(wid) = self.window_showing_buffer(parent_buffer_id) {
                        self.focus_buffer_in_window(wid, child).await?;
                        effects.push(AppEffect::RenderWindow(wid));
                    } else {
                        self.reconcile_visibility_and_painting().await?;
                    }
                    effects.push(AppEffect::SaveSession);
                } else {
                    let target = self.window_showing_buffer(parent_buffer_id).filter(|_| !background);
                    let (_, mut open_eff) = self.open_urls_at(target, vec![url], ctx).await?;
                    effects.append(&mut open_eff);
                }
            }
            EngineEvent::PopupClosed { buffer_id, runtime_gen } => {
                if self.buffers.get(&buffer_id).is_some_and(|b| b.accept_event(runtime_gen)) {
                    self.mark_windows_showing_buffer(buffer_id, &mut effects);
                    self.delete_buffer(buffer_id).await?;
                    effects.push(AppEffect::SaveSession);
                }
            }
            EngineEvent::EditableFocusChanged {
                buffer_id,
                runtime_gen,
                is_editable,
                tag: _,
            } => {
                let Some(buf) = self.buffers.get_mut(&buffer_id) else {
                    return Ok(effects);
                };
                if !buf.accept_event(runtime_gen) {
                    return Ok(effects);
                }
                buf.editable_focused = is_editable;
                if self.config.keymap.auto_insert_on_editable
                    && buf.input_mode != InputMode::Passthrough
                {
                    buf.input_mode = if is_editable {
                        InputMode::Insert
                    } else {
                        InputMode::Normal
                    };
                }
                self.mark_windows_showing_buffer(buffer_id, &mut effects);
            }
            EngineEvent::PermissionRequested {
                req_id,
                buffer_id,
                runtime_gen,
                origin,
                embedder,
                permission,
            } => {
                let Some(ctx) = self
                    .buffers
                    .get(&buffer_id)
                    .filter(|b| b.accept_event(runtime_gen))
                    .map(|b| b.context.clone())
                else {
                    let _ = self.engine.respond_permission(req_id, false, false).await;
                    return Ok(effects);
                };
                if let Ok(Some(saved)) = self.sqlite.get_permission(&ctx, &origin, &embedder, &permission) {
                    self.engine.respond_permission(req_id, saved, true).await?;
                    return Ok(effects);
                }
                if let Some(wid) = self.window_showing_buffer(buffer_id) {
                    let cands = vec![
                        PromptCandidate {
                            id: "allow_once".to_string(),
                            primary: "Allow Once".to_string(),
                            secondary: format!("{permission} from {origin} on {embedder}"),
                            source_label: "Permission".to_string(),
                            hint_code: None,
                            payload: serde_json::json!({}),
                        },
                        PromptCandidate {
                            id: "allow_always".to_string(),
                            primary: "Allow Always".to_string(),
                            secondary: origin.clone(),
                            source_label: "Permission".to_string(),
                            hint_code: None,
                            payload: serde_json::json!({}),
                        },
                        PromptCandidate {
                            id: "deny".to_string(),
                            primary: "Deny".to_string(),
                            secondary: origin.clone(),
                            source_label: "Permission".to_string(),
                            hint_code: None,
                            payload: serde_json::json!({}),
                        },
                    ];
                    let session = PromptSession::new(
                        PromptKind::PermissionPrompt {
                            runtime_gen,
                            req_id,
                            buffer_id,
                            origin,
                            embedder,
                            permission,
                        },
                        "Permission Request",
                        "",
                        cands,
                        PromptActionKind::SubmitPermission,
                        vec![
                            PromptActionEntry {
                                kind: PromptActionKind::RememberPermission { allow: true },
                                label: "Allow Always".to_string(),
                            },
                            PromptActionEntry {
                                kind: PromptActionKind::RememberPermission { allow: false },
                                label: "Deny Always".to_string(),
                            },
                        ],
                    );
                    self.install_prompt(wid, session);
                    effects.push(AppEffect::RenderWindow(wid));
                } else {
                    self.engine.respond_permission(req_id, false, false).await?;
                }
            }
            EngineEvent::DialogRequested {
                req_id,
                buffer_id,
                runtime_gen,
                kind,
                message,
                default_text,
            } => {
                if !self
                    .buffers
                    .get(&buffer_id)
                    .is_some_and(|b| b.accept_event(runtime_gen))
                {
                    let _ = self.engine.respond_dialog(req_id, false, None).await;
                    return Ok(effects);
                }
                if let Some(wid) = self.window_showing_buffer(buffer_id) {
                    let label = format!("{kind:?}: {message}");
                    let session = PromptSession::new(
                        PromptKind::JsDialogPrompt {
                            runtime_gen,
                            req_id,
                            buffer_id,
                            kind,
                            message,
                        },
                        label,
                        default_text.unwrap_or_default(),
                        vec![
                            PromptCandidate {
                                id: "ok".to_string(),
                                primary: "Accept / OK".to_string(),
                                secondary: String::new(),
                                source_label: "Dialog".to_string(),
                                hint_code: None,
                                payload: serde_json::json!({}),
                            },
                        ],
                        PromptActionKind::JsDialogAccept,
                        vec![PromptActionEntry {
                            kind: PromptActionKind::JsDialogDismiss,
                            label: "Cancel / Dismiss".to_string(),
                        }],
                    );
                    self.install_prompt(wid, session);
                    effects.push(AppEffect::RenderWindow(wid));
                } else {
                    self.engine.respond_dialog(req_id, false, None).await?;
                }
            }
            EngineEvent::FileChooserRequested {
                req_id,
                buffer_id,
                runtime_gen,
                multiple,
                accept: _,
            } => {
                if !self
                    .buffers
                    .get(&buffer_id)
                    .is_some_and(|b| b.accept_event(runtime_gen))
                {
                    let _ = self.engine.respond_file_chooser(req_id, vec![]).await;
                    return Ok(effects);
                }
                if let Some(wid) = self.window_showing_buffer(buffer_id) {
                    let cands = list_home_files_candidates();
                    let session = PromptSession::new(
                        PromptKind::FileChooser {
                            runtime_gen,
                            req_id,
                            buffer_id,
                            multiple,
                        },
                        if multiple {
                            "Choose File(s) [Tab: mark]"
                        } else {
                            "Choose File"
                        },
                        "",
                        cands,
                        PromptActionKind::SubmitFiles,
                        vec![],
                    );
                    self.install_prompt(wid, session);
                    effects.push(AppEffect::RenderWindow(wid));
                } else {
                    self.engine.respond_file_chooser(req_id, vec![]).await?;
                }
            }
            EngineEvent::DownloadStarted {
                retry_of,
                download_id,
                buffer_id,
                url,
                filename: _,
                total_bytes,
                save_path,
            } => {
                let context = retry_of.as_ref().and_then(|id| self.downloads.iter().find(|d| &d.id == id))
                    .map(|d| &d.context).or_else(|| self.buffers.get(&buffer_id).map(|b| &b.context));
                let Some(context) = context.cloned() else { return Ok(effects); };
                let rec = DownloadRecord {
                    id: download_id,
                    context,
                    source: (buffer_id.0 != 0).then_some(buffer_id),
                    url,
                    save_path: save_path.clone(),
                    total_bytes,
                    received_bytes: 0,
                    state: DownloadState::InProgress,
                    started_at: Utc::now().timestamp(),
                };
                let _ = self.sqlite.upsert_download(&rec);
                self.downloads.insert(0, rec);
                self.push_message(format!("Downloading -> {save_path}"));
                effects.extend(self.windows.keys().copied().map(AppEffect::RenderWindow));
            }
            EngineEvent::DownloadProgress {
                download_id,
                received_bytes,
                total_bytes,
                state,
            } => {
                if let Some(rec) = self.downloads.iter_mut().find(|d| d.id == download_id) {
                    rec.received_bytes = received_bytes;
                    if total_bytes.is_some() {
                        rec.total_bytes = total_bytes;
                    }
                    rec.state = state;
                    let _ = self.sqlite.upsert_download(rec);
                    effects.extend(self.windows.keys().copied().map(AppEffect::RenderWindow));
                }
            }
            EngineEvent::FindResult {
                buffer_id,
                runtime_gen,
                active_match,
                total_matches,
                final_update: _,
            } => {
                if self
                    .buffers
                    .get(&buffer_id)
                    .is_some_and(|b| b.accept_event(runtime_gen))
                    && let Some(wid) = self.window_showing_buffer(buffer_id)
                {
                    self.set_echo(wid, format!("Find: {active_match}/{total_matches}"));
                    effects.push(AppEffect::RenderWindow(wid));
                }
            }
            EngineEvent::RuntimeCrashed {
                buffer_id,
                runtime_gen,
                reason,
                exit_code,
            } => {
                effects.extend(self.cancel_page_requests(None, Some((buffer_id, runtime_gen)), true).await);
                if let Some(buf) = self.buffers.get_mut(&buffer_id)
                    && buf.mark_crashed(runtime_gen, format!("{reason} (exit {exit_code})"))
                {
                    self.push_message(format!("Buffer #{} crashed: {reason}", buffer_id.0));
                    self.mark_windows_showing_buffer(buffer_id, &mut effects);
                }
            }
            EngineEvent::RuntimeDestroyed {
                buffer_id,
                runtime_gen,
            } => {
                if let Some(buf) = self.buffers.get_mut(&buffer_id)
                    && buf.accept_event(runtime_gen)
                    && buf.lifecycle == BufferLifecycle::Unloading
                {
                    buf.mark_closed();
                }
            }
            EngineEvent::EngineReady { display_scale, .. } => {
                if display_scale > 0.0 && display_scale.is_finite() {
                    self.engine_display_scale = display_scale;
                }
            }
            EngineEvent::CommandResponse { .. } => {}
        }
        Ok(effects)
    }

    async fn apply_mode_set(
        &mut self,
        buffer_id: BufferId,
        runtime_gen: RuntimeGen,
        prev: Vec<String>,
        desired: Vec<String>,
        is_in_page: bool,
    ) -> Result<()> {
        if let Some(buf) = self.buffers.get_mut(&buffer_id) {
            buf.modes = desired.clone();
        }
        let blk = desired.iter().any(|m| m == "blocker-mode");
        let _ = self.engine.set_blocker_enabled(buffer_id, runtime_gen, blk).await;
        let ns = desired.iter().any(|m| m == "no-script-mode");
        let _ = self.engine.set_no_script(buffer_id, runtime_gen, ns).await;

        let had_dark = prev.iter().any(|m| m == "dark-mode");
        let wants_dark = desired.iter().any(|m| m == "dark-mode");
        if wants_dark && (!had_dark || !is_in_page) {
            if let Some(buf) = self.buffers.get_mut(&buffer_id) {
                buf.css_keys.remove("dark-mode");
            }
            if let Ok(key) = self
                .engine
                .insert_css(buffer_id, runtime_gen, DEFAULT_DARK_MODE_CSS)
                .await
                && let Some(buf) = self.buffers.get_mut(&buffer_id)
            {
                buf.css_keys.insert("dark-mode".to_string(), key);
            }
        } else if !wants_dark
            && had_dark
            && let Some(k) = self
                .buffers
                .get_mut(&buffer_id)
                .and_then(|b| b.css_keys.remove("dark-mode"))
        {
            let _ = self.engine.remove_css(buffer_id, runtime_gen, &k).await;
        }
        Ok(())
    }

    pub async fn handle_engine_worker_exit(&mut self) -> Vec<AppEffect> {
        let mut effects = self.cancel_page_requests(None, None, false).await;
        self.engine_recovering = true;
        for buf in self.buffers.values_mut() {
            if matches!(buf.context, StorageContext::Ssh { .. }) {
                self.unrouted_partitions.insert(buf.context.partition_name());
            }
            if buf.active_runtime.is_some() {
                buf.suspend();
            }
        }
        self.push_message("sunami-engine worker exited; suspended live buffers");
        for (&wid, win) in &mut self.windows {
            win.echo_message = Some("Engine worker restarting...".to_string());
            effects.push(AppEffect::RenderWindow(wid));
        }
        effects
    }

    pub async fn reload_visible_suspended_buffers(&mut self) -> Result<Vec<AppEffect>> {
        let pairs: Vec<(WindowId, PaneId)> = self
            .windows
            .iter()
            .flat_map(|(&wid, w)| w.pane_tree.root.leaves().into_iter().map(move |l| (wid, l.id)))
            .collect();
        for (wid, pid) in pairs {
            self.ensure_pane_buffer_awake(wid, pid).await?;
        }
        Ok(self
            .windows
            .keys()
            .copied()
            .map(AppEffect::RenderWindow)
            .collect())
    }

    pub fn snapshot_for_window(&mut self, window_id: WindowId) -> Option<WindowRenderSnapshot> {
        let all_bufs: Vec<&WebBuffer> = self.buffers.values().collect();
        let win = self.windows.get_mut(&window_id)?;
        let prompt_rows = win.prompt.as_ref().map_or(0, PromptSession::desired_rows);
        let borders = win.pane_tree.compute_layout(
            win.cols,
            win.rows,
            win.cell_w,
            win.cell_h,
            prompt_rows,
        );

        let focused_web = match win.pane_tree.focused_leaf().target {
            PaneTarget::WebBuffer(id) => Some(id),
            PaneTarget::InternalBuffer(_) => win.last_focused_web_buffer,
        }
        .and_then(|id| self.buffers.get(&id));

        let mut panes = Vec::new();
        for leaf in win.pane_tree.root.leaves() {
            let content = match leaf.target {
                PaneTarget::WebBuffer(bid) => {
                    if let Some(buf) = self.buffers.get(&bid) {
                        let crash_reason = match &buf.lifecycle {
                            BufferLifecycle::Crashed { reason } => Some(reason.clone()),
                            _ => None,
                        };
                        PaneContentSnapshot::Web {
                            buffer_id: bid,
                            lifecycle: buf.lifecycle.clone(),
                            crash_reason,
                            has_frame: buf.last_frame.is_some(),
                        }
                    } else {
                        PaneContentSnapshot::Web {
                            buffer_id: bid,
                            lifecycle: BufferLifecycle::Closed,
                            crash_reason: None,
                            has_frame: false,
                        }
                    }
                }
                PaneTarget::InternalBuffer(kind) => {
                    let view = build_internal_buffer_view(
                        kind,
                        &all_bufs,
                        focused_web,
                        &self.commands,
                        &self.keymaps,
                        &self.downloads,
                        &self.messages,
                    );
                    PaneContentSnapshot::Internal(render_snapshot(
                        kind,
                        &view,
                        leaf.internal_scroll,
                        leaf.internal_selected,
                    ))
                }
            };
            panes.push(PaneRenderSnapshot {
                pane_id: leaf.id,
                focused: leaf.id == win.pane_tree.focused_pane,
                cell_rect: leaf.cell_rect,
                visible_rows: leaf.visible_rows,
                crop_height_px: leaf.crop_height_px,
                full_pixel_rect: leaf.pixel_rect,
                content,
            });
        }

        let focused_leaf = win.pane_tree.focused_leaf();
        let status_bar = match focused_leaf.target {
            PaneTarget::WebBuffer(bid) => {
                let buf = self.buffers.get(&bid);
                let input_mode = if win.prompt.is_some() {
                    if matches!(
                        win.prompt.as_ref().map(|p| &p.kind),
                        Some(PromptKind::FollowHint { .. })
                    ) {
                        InputMode::Hint
                    } else {
                        InputMode::Prompt
                    }
                } else {
                    buf.map_or(InputMode::Normal, |b| b.input_mode)
                };
                let buf_idx = self
                    .buffers
                    .keys()
                    .position(|k| *k == bid)
                    .map_or(0, |p| p + 1);
                StatusBarSnapshot {
                    input_mode,
                    context_badge: buf.map_or_else(
                        || win.default_context.badge(),
                        |b| b.context.badge(),
                    ),
                    loading: buf.is_some_and(|b| b.loading),
                    progress_pct: buf.map_or(0, |b| b.progress),
                    title: buf.map_or_else(String::new, |b| b.title.clone()),
                    url: buf.map_or_else(String::new, |b| b.url.clone()),
                    active_modes: buf
                        .map(|b| self.modes.badge_list(&b.modes))
                        .unwrap_or_default(),
                    mouse_enabled: win.mouse_enabled,
                    ssh_disconnected: win.ssh_disconnected,
                    buffer_index: buf_idx,
                    buffer_count: self.buffers.len(),
                    echo_message: win.echo_message.clone(),
                }
            }
            PaneTarget::InternalBuffer(kind) => StatusBarSnapshot {
                input_mode: if win.prompt.is_some() {
                    InputMode::Prompt
                } else {
                    InputMode::Normal
                },
                context_badge: win.default_context.badge(),
                loading: false,
                progress_pct: 100,
                title: kind.title().to_string(),
                url: String::new(),
                active_modes: vec![],
                mouse_enabled: win.mouse_enabled,
                ssh_disconnected: win.ssh_disconnected,
                buffer_index: 0,
                buffer_count: self.buffers.len(),
                echo_message: win.echo_message.clone(),
            },
        };

        Some(WindowRenderSnapshot {
            window_id,
            cols: win.cols,
            rows: win.rows,
            focused_pane: win.pane_tree.focused_pane,
            panes,
            borders,
            prompt: win.prompt.as_ref().map(PromptSession::to_snapshot),
            status_bar,
        })
    }

    pub fn session_snapshot(&self) -> SessionSnapshot {
        let buffers = self
            .buffers
            .values()
            .filter(|b| !b.context.is_ephemeral() && !b.is_devtools)
            .map(|b| SavedBuffer {
                id: b.id,
                context: b.context.clone(),
                history: b.history.clone(),
                modes: b.modes.clone(),
                is_pinned: b.is_pinned,
            })
            .collect();
        SessionSnapshot {
            schema_version: crate::session::SESSION_SCHEMA_VERSION,
            buffers,
            windows: self.windows.values().filter(|w| !w.default_context.is_ephemeral())
                .filter_map(|w| Some(SavedWindow {
                    context: w.default_context.clone(),
                    layout: SavedPane::from_node(&w.pane_tree.root, w.pane_tree.focused_pane)?,
                })).chain(self.restored_windows.iter().cloned()).collect(),
            active_buffer_id: self
                .windows
                .values()
                .next()
                .and_then(|w| w.last_focused_web_buffer).or(self.restored_active),
        }
    }

    pub fn save_session_now(&self) -> Result<()> {
        self.session_store.save(&self.session_snapshot())
    }

    fn focused_target_and_mode(&self, window_id: WindowId) -> Option<(PaneTarget, InputMode)> {
        let win = self.windows.get(&window_id)?;
        let target = win.pane_tree.focused_leaf().target.clone();
        let mode = match &target {
            PaneTarget::WebBuffer(bid) => self
                .buffers
                .get(bid)
                .map_or(InputMode::Normal, |b| b.input_mode),
            PaneTarget::InternalBuffer(_) => InputMode::Normal,
        };
        Some((target, mode))
    }

    fn focused_web_buffer_id(&self, window_id: WindowId) -> Option<BufferId> {
        let win = self.windows.get(&window_id)?;
        match win.pane_tree.focused_leaf().target {
            PaneTarget::WebBuffer(id) => Some(id),
            PaneTarget::InternalBuffer(_) => None,
        }
    }

    fn window_context(&self, window_id: WindowId) -> StorageContext {
        self.focused_web_buffer_id(window_id)
            .and_then(|bid| self.buffers.get(&bid))
            .map(|b| b.context.clone())
            .unwrap_or_else(|| {
                self.windows
                    .get(&window_id)
                    .map(|w| w.default_context.clone())
                    .unwrap_or_else(|| StorageContext::Profile {
                        name: self.config.general.default_profile.clone(),
                    })
            })
    }

    fn active_profile_id(&self, window_id: WindowId) -> String {
        self.window_context(window_id)
            .profile_id()
            .map(str::to_string)
            .unwrap_or_else(|| self.config.general.default_profile.clone())
    }

    fn window_showing_buffer(&self, buffer_id: BufferId) -> Option<WindowId> {
        // A shared page's current input and viewport owner gets its popups
        // and page prompts, even when another terminal attached first.
        if let Some((wid, pid)) = self.viewport_owners.owner(buffer_id)
            && self.windows.get(&wid).and_then(|w| w.pane_tree.root.find_leaf(pid))
                .is_some_and(|leaf| leaf.target == PaneTarget::WebBuffer(buffer_id))
        {
            return Some(wid);
        }
        self.windows.iter().find_map(|(&wid, w)| {
            w.pane_tree
                .root
                .leaves()
                .iter()
                .any(|l| l.target == PaneTarget::WebBuffer(buffer_id))
                .then_some(wid)
        })
    }

    fn mark_windows_showing_buffer(&self, buffer_id: BufferId, effects: &mut Vec<AppEffect>) {
        for (&wid, win) in &self.windows {
            if win
                .pane_tree
                .root
                .leaves()
                .iter()
                .any(|l| l.target == PaneTarget::WebBuffer(buffer_id))
            {
                effects.push(AppEffect::RenderWindow(wid));
            }
        }
    }

    fn set_echo(&mut self, window_id: WindowId, msg: impl Into<String>) {
        let msg = msg.into();
        self.push_message(&msg);
        if let Some(w) = self.windows.get_mut(&window_id) {
            w.echo_message = Some(msg);
        }
    }

    fn recompute_window_layout(&mut self, window_id: WindowId) {
        if let Some(win) = self.windows.get_mut(&window_id) {
            let prompt_rows = win.prompt.as_ref().map_or(0, PromptSession::desired_rows);
            win.pane_tree
                .compute_layout(win.cols, win.rows, win.cell_w, win.cell_h, prompt_rows);
        }
    }

    fn take_prompt(&mut self, wid: WindowId) -> Option<PromptSession> {
        let win = self.windows.get_mut(&wid)?;
        std::mem::replace(&mut win.prompt, win.queued_prompts.pop_front())
    }

    async fn dismiss_page_request(&self, kind: PromptKind) {
        let _ = match kind {
            PromptKind::PermissionPrompt { req_id, .. } => self.engine.respond_permission(req_id, false, false).await,
            PromptKind::JsDialogPrompt { req_id, .. } => self.engine.respond_dialog(req_id, false, None).await,
            PromptKind::FileChooser { req_id, .. } => self.engine.respond_file_chooser(req_id, vec![]).await,
            _ => Ok(()),
        };
    }

    async fn cancel_page_requests(&mut self, window: Option<WindowId>, owner: Option<(BufferId, RuntimeGen)>,
        worker_alive: bool) -> Vec<AppEffect> {
        let mut cancelled = Vec::new();
        let mut affected = Vec::new();
        for (&wid, win) in &mut self.windows {
            if window.is_some_and(|target| target != wid) { continue; }
            let previous_count = cancelled.len();
            let mut keep = VecDeque::new();
            for prompt in win.prompt.take().into_iter().chain(win.queued_prompts.drain(..)) {
                if prompt.kind.page_owner().is_some_and(|page| owner.is_none_or(|target| page == target)) {
                    cancelled.push(prompt.kind);
                } else {
                    keep.push_back(prompt);
                }
            }
            win.prompt = keep.pop_front();
            win.queued_prompts = keep;
            if cancelled.len() != previous_count { affected.push(wid); }
        }
        if worker_alive {
            for kind in cancelled { self.dismiss_page_request(kind).await; }
        }
        for &wid in &affected { self.recompute_window_layout(wid); }
        affected.into_iter().map(AppEffect::RenderWindow).collect()
    }

    fn install_prompt(&mut self, window_id: WindowId, session: PromptSession) {
        if let Some(win) = self.windows.get_mut(&window_id) {
            let max_rows = ((win.rows as f32 * 0.45).floor() as u16).clamp(4, 14);
            let mut s = session;
            s.max_rows = max_rows;
            if win.prompt.as_ref().is_some_and(|p| p.kind.page_owner().is_some()) ||
                (s.kind.page_owner().is_some() && win.prompt.is_some()) {
                win.queued_prompts.push_back(s);
            } else {
                win.prompt = Some(s);
            }
            let prompt_rows = win.prompt.as_ref().map_or(0, PromptSession::desired_rows);
            win.pane_tree
                .compute_layout(win.cols, win.rows, win.cell_w, win.cell_h, prompt_rows);
        }
    }

    fn set_pane_target(&mut self, window_id: WindowId, target: PaneTarget) {
        if let Some(win) = self.windows.get_mut(&window_id) {
            let leaf = win.pane_tree.focused_leaf_mut();
            leaf.target = target;
            leaf.internal_scroll = 0;
            leaf.internal_selected = 0;
        }
    }

    fn move_internal_selection(&mut self, window_id: WindowId, delta: isize) {
        let all_bufs: Vec<&WebBuffer> = self.buffers.values().collect();
        let Some(win) = self.windows.get_mut(&window_id) else {
            return;
        };
        let PaneTarget::InternalBuffer(kind) = win.pane_tree.focused_leaf().target else {
            return;
        };
        let focused_web = win.last_focused_web_buffer.and_then(|id| self.buffers.get(&id));
        let view = build_internal_buffer_view(
            kind,
            &all_bufs,
            focused_web,
            &self.commands,
            &self.keymaps,
            &self.downloads,
            &self.messages,
        );
        let len = view.lines.len();
        if len == 0 {
            return;
        }
        let leaf = win.pane_tree.focused_leaf_mut();
        let next = (leaf.internal_selected as isize + delta).clamp(0, (len - 1) as isize) as usize;
        leaf.internal_selected = next;
        let vis = usize::from(leaf.visible_rows).max(1);
        if leaf.internal_selected < leaf.internal_scroll {
            leaf.internal_scroll = leaf.internal_selected;
        } else if leaf.internal_selected >= leaf.internal_scroll + vis {
            leaf.internal_scroll = leaf.internal_selected + 1 - vis;
        }
    }

    async fn activate_internal_row(
        &mut self,
        window_id: WindowId,
        command: &str,
        effects: &mut Vec<AppEffect>,
    ) -> Result<()> {
        let action = {
            let all_bufs: Vec<&WebBuffer> = self.buffers.values().collect();
            let Some(win) = self.windows.get(&window_id) else {
                return Ok(());
            };
            let leaf = win.pane_tree.focused_leaf();
            let PaneTarget::InternalBuffer(kind) = leaf.target else {
                return Ok(());
            };
            let focused_web = win.last_focused_web_buffer.and_then(|id| self.buffers.get(&id));
            let view = build_internal_buffer_view(
                kind,
                &all_bufs,
                focused_web,
                &self.commands,
                &self.keymaps,
                &self.downloads,
                &self.messages,
            );
            let idx = leaf.internal_selected;
            if command == "internal-delete" {
                view.delete_actions.get(idx).cloned()
            } else if command == "internal-yank" {
                view.yank_actions.get(idx).cloned()
            } else if command == "internal-toggle-suspend" {
                view.toggle_suspend_actions.get(idx).cloned()
            } else {
                view.row_actions.get(idx).cloned()
            }
        };
        match action {
            Some(InternalRowAction::Download(id)) => {
                let Some(record) = self.downloads.iter().find(|d| d.id == id) else { return Ok(()); };
                use sunami_proto::DownloadAction;
                let action = match command {
                    "internal-activate" => DownloadAction::Reveal { path: record.save_path.clone() },
                    "internal-cancel-download" if record.state == DownloadState::InProgress => DownloadAction::Cancel { id },
                    "internal-retry-download" if matches!(record.state, DownloadState::Cancelled | DownloadState::Interrupted) => {
                        if record.context.is_ephemeral() && !self.buffers.values().any(|b| b.context == record.context) {
                            self.set_echo(window_id, "Original download context has closed".to_string());
                            return Ok(());
                        }
                        DownloadAction::Retry { id, partition: record.context.partition_name(),
                            source: record.source, url: record.url.clone() }
                    }
                    "internal-yank" => {
                        self.copy_text_effect(window_id, record.save_path.clone(), effects);
                        return Ok(());
                    }
                    _ => return Ok(()),
                };
                self.engine.control_download(action).await?;
            }
            _ if matches!(command, "internal-cancel-download" | "internal-retry-download") => {}
            Some(InternalRowAction::FocusBuffer(bid)) => {
                self.focus_buffer_in_window(window_id, bid).await?;
            }
            Some(InternalRowAction::ToggleSuspendBuffer(bid)) => {
                if self
                    .buffers
                    .get(&bid)
                    .is_some_and(|b| b.active_runtime.is_some())
                {
                    self.suspend_buffer(bid).await?;
                } else {
                    self.focus_buffer_in_window(window_id, bid).await?;
                }
            }
            Some(InternalRowAction::DeleteBuffer(bid)) => {
                self.delete_buffer(bid).await?;
                self.clamp_internal_selection(window_id);
                self.buffer_list_changed(effects);
            }
            Some(InternalRowAction::JumpHistoryNode(bid, nid)) => {
                self.jump_to_history_node(bid, nid).await?;
                self.focus_buffer_in_window(window_id, bid).await?;
            }
            Some(InternalRowAction::YankText(text)) => {
                self.copy_text_effect(window_id, text, effects);
            }
            Some(InternalRowAction::None) | None => {}
        }
        Ok(())
    }

    async fn scroll_step(&self, buffer_id: Option<BufferId>, dx: f64, dy: f64) -> Result<()> {
        if let Some(bid) = buffer_id
            && let Some(rg) = self.buffers.get(&bid).and_then(|b| b.active_runtime)
        {
            self.engine.scroll_by(bid, rg, dx, dy).await?;
        }
        Ok(())
    }

    fn open_set_url_prompt(&mut self, window_id: WindowId, new_buffer: bool, prefill: String) {
        let mut cands = Vec::new();
        for buf in self.buffers.values() {
            cands.push(PromptCandidate {
                id: format!("buf_{}", buf.id.0),
                primary: buf.title.clone(),
                secondary: buf.url.clone(),
                source_label: "Open Buffer".to_string(),
                hint_code: None,
                payload: serde_json::json!({ "url": buf.url, "buffer_id": buf.id.0 }),
            });
        }
        let profile = self.active_profile_id(window_id);
        if let Ok(bms) = self.sqlite.list_bookmarks(&profile) {
            for b in bms {
                cands.push(PromptCandidate {
                    id: format!("bm_{}", b.id),
                    primary: b.title,
                    secondary: b.url.clone(),
                    source_label: "Bookmark".to_string(),
                    hint_code: None,
                    payload: serde_json::json!({ "url": b.url }),
                });
            }
        }
        if let Ok(visits) = self.sqlite.recent_visits(&profile, 200) {
            for (i, v) in visits.into_iter().enumerate() {
                cands.push(PromptCandidate {
                    id: format!("hist_{i}"),
                    primary: if v.title.is_empty() {
                        v.url.clone()
                    } else {
                        v.title
                    },
                    secondary: v.url.clone(),
                    source_label: "History".to_string(),
                    hint_code: None,
                    payload: serde_json::json!({ "url": v.url }),
                });
            }
        }

        let default_action = if new_buffer {
            PromptActionKind::OpenNewBuffer { background: false }
        } else {
            PromptActionKind::NavigateCurrent
        };
        let session = PromptSession::new(
            PromptKind::SetUrl {
                new_buffer,
                background: false,
            },
            if new_buffer {
                "Open URL (New Buffer)"
            } else {
                "Open URL"
            },
            prefill,
            cands,
            default_action,
            vec![
                PromptActionEntry {
                    kind: PromptActionKind::OpenInSplit,
                    label: "Open in Split Pane".to_string(),
                },
                PromptActionEntry {
                    kind: PromptActionKind::OpenNewBuffer { background: true },
                    label: "Open in Background Buffer".to_string(),
                },
                PromptActionEntry {
                    kind: PromptActionKind::OpenNewPrivateBuffer,
                    label: "Open in Private Buffer".to_string(),
                },
                PromptActionEntry {
                    kind: PromptActionKind::CopyUrl,
                    label: "Copy URL".to_string(),
                },
            ],
        );
        self.install_prompt(window_id, session);
    }

    fn open_switch_buffer_prompt(&mut self, window_id: WindowId) {
        let cands: Vec<PromptCandidate> = self
            .buffers
            .values()
            .map(|b| PromptCandidate {
                id: format!("buf_{}", b.id.0),
                primary: format!("#{} {}", b.id.0, b.title),
                secondary: format!("{}  [{}]", b.url, b.context.badge()),
                source_label: "Buffer".to_string(),
                hint_code: None,
                payload: serde_json::json!({ "buffer_id": b.id.0 }),
            })
            .collect();
        let session = PromptSession::new(
            PromptKind::SwitchBuffer,
            "Switch Buffer",
            "",
            cands,
            PromptActionKind::SwitchBuffer,
            vec![
                PromptActionEntry {
                    kind: PromptActionKind::SuspendBuffer,
                    label: "Suspend Selected Buffer(s)".to_string(),
                },
                PromptActionEntry {
                    kind: PromptActionKind::DeleteBuffer,
                    label: "Delete Selected Buffer(s)".to_string(),
                },
            ],
        );
        self.install_prompt(window_id, session);
    }

    fn open_execute_command_prompt(&mut self, window_id: WindowId) {
        let cands: Vec<PromptCandidate> = self
            .commands
            .all()
            .map(|c| PromptCandidate {
                id: c.name.to_string(),
                primary: c.name.to_string(),
                secondary: c.doc.to_string(),
                source_label: "Command".to_string(),
                hint_code: None,
                payload: serde_json::json!({ "command": c.name }),
            })
            .collect();
        let session = PromptSession::new(
            PromptKind::ExecuteCommand,
            "Execute Command",
            "",
            cands,
            PromptActionKind::RunCommand,
            vec![],
        );
        self.install_prompt(window_id, session);
    }

    fn open_history_query_prompt(
        &mut self,
        window_id: WindowId,
        buffer_id: BufferId,
        forwards_only: bool,
    ) {
        let Some(buf) = self.buffers.get(&buffer_id) else {
            return;
        };
        let nodes = if forwards_only {
            buf.history.forward_branches()
        } else {
            buf.history.all_nodes()
        };
        let cands: Vec<PromptCandidate> = nodes
            .into_iter()
            .map(|n| PromptCandidate {
                id: format!("node_{}", n.id.0),
                primary: if n.title.is_empty() {
                    n.url.clone()
                } else {
                    n.title.clone()
                },
                secondary: n.url.clone(),
                source_label: "History".to_string(),
                hint_code: None,
                payload: serde_json::json!({ "buffer_id": buffer_id.0, "node_id": n.id.0 }),
            })
            .collect();
        let session = PromptSession::new(
            if forwards_only {
                PromptKind::HistoryForwardsQuery { buffer_id }
            } else {
                PromptKind::HistoryAllQuery { buffer_id }
            },
            if forwards_only {
                "Forward History Branches"
            } else {
                "Buffer History"
            },
            "",
            cands,
            PromptActionKind::JumpToHistoryNode,
            vec![],
        );
        self.install_prompt(window_id, session);
    }

    fn show_hint_prompt(
        &mut self,
        window_id: WindowId,
        buffer_id: BufferId,
        new_tab: bool,
        copy_only: bool,
        hints: Vec<sunami_proto::HintItem>,
    ) {
        let cands: Vec<PromptCandidate> = hints
            .into_iter()
            .map(|h| PromptCandidate {
                id: format!("hint_{}", h.hint_id),
                primary: if h.text.is_empty() {
                    format!("<{}>", h.tag)
                } else {
                    h.text
                },
                secondary: h.url.clone(),
                source_label: "Hint".to_string(),
                hint_code: Some(h.code),
                payload: serde_json::json!({ "hint_id": h.hint_id, "url": h.url }),
            })
            .collect();
        let default_action = if copy_only {
            PromptActionKind::CopyUrl
        } else {
            PromptActionKind::ClickHint { new_tab }
        };
        let mut session = PromptSession::new(
            PromptKind::FollowHint {
                buffer_id,
                new_tab,
                copy_only,
            },
            if copy_only {
                "Copy Hint URL"
            } else if new_tab {
                "Follow Hint (New Buffer)"
            } else {
                "Follow Hint"
            },
            "",
            cands,
            default_action,
            vec![
                PromptActionEntry {
                    kind: PromptActionKind::ClickHint { new_tab: true },
                    label: "Open in Background Buffer(s)".to_string(),
                },
                PromptActionEntry {
                    kind: PromptActionKind::OpenInSplit,
                    label: "Open in Split Pane".to_string(),
                },
                PromptActionEntry {
                    kind: PromptActionKind::CopyUrl,
                    label: "Copy URL(s)".to_string(),
                },
            ],
        );
        session.auto_follow_hints = self.config.hints.auto_follow;
        self.install_prompt(window_id, session);
    }

    fn copy_text_effect(
        &mut self,
        window_id: WindowId,
        text: String,
        effects: &mut Vec<AppEffect>,
    ) {
        self.clipboard_fallback = text.clone();
        if std::env::var_os("SUNAMI_MEMORY_CLIPBOARD").is_none()
            && let Ok(mut cb) = arboard::Clipboard::new()
        {
            let _ = cb.set_text(text.clone());
        }
        self.set_echo(window_id, format!("Copied: {}", text.lines().next().unwrap_or("")));
        effects.push(AppEffect::ClipboardCopy {
            window_id,
            text,
            osc52: self.config.clipboard.osc52,
        });
    }

    fn read_clipboard(&self) -> String {
        if std::env::var_os("SUNAMI_MEMORY_CLIPBOARD").is_none()
            && let Ok(mut cb) = arboard::Clipboard::new()
            && let Ok(text) = cb.get_text()
        {
            return text;
        }
        self.clipboard_fallback.clone()
    }

    fn clamp_internal_selection(&mut self, window_id: WindowId) {
        let all_bufs: Vec<&WebBuffer> = self.buffers.values().collect();
        let Some(win) = self.windows.get_mut(&window_id) else {
            return;
        };
        let PaneTarget::InternalBuffer(kind) = win.pane_tree.focused_leaf().target else {
            return;
        };
        let focused_web = win.last_focused_web_buffer.and_then(|id| self.buffers.get(&id));
        let view = build_internal_buffer_view(
            kind,
            &all_bufs,
            focused_web,
            &self.commands,
            &self.keymaps,
            &self.downloads,
            &self.messages,
        );
        let len = view.lines.len();
        let leaf = win.pane_tree.focused_leaf_mut();
        leaf.internal_selected = leaf.internal_selected.min(len.saturating_sub(1));
        leaf.internal_scroll = leaf.internal_scroll.min(leaf.internal_selected);
    }
}

pub fn resolve_effective_dpr(
    requested: f64,
    engine_display_scale: f64,
    cell_w: u16,
    cell_h: u16,
) -> f64 {
    if requested > 0.0 && requested.is_finite() {
        return requested.clamp(0.5, 4.0);
    }
    let scale = if engine_display_scale > 0.0 && engine_display_scale.is_finite() {
        engine_display_scale
    } else {
        1.0
    };
    if scale > 1.0 && cell_h > 0 && cell_h <= 22 && cell_w > 0 && cell_w <= 12 {
        return 1.0;
    }
    scale
}

fn list_home_files_candidates() -> Vec<PromptCandidate> {
    let mut out = Vec::new();
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
        return out;
    };
    for dir in [home.join("Desktop"), home.join("Downloads"), home] {
        if let Ok(entries) = std::fs::read_dir(&dir) {
            for entry in entries.filter_map(Result::ok).take(40) {
                let p = entry.path();
                if p.is_file() {
                    let name = p
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .to_string();
                    let full = p.to_string_lossy().to_string();
                    out.push(PromptCandidate {
                        id: full.clone(),
                        primary: name,
                        secondary: full.clone(),
                        source_label: "File".to_string(),
                        hint_code: None,
                        payload: serde_json::json!({ "path": full }),
                    });
                }
            }
        }
    }
    out
}

fn expand_tilde_path(raw: &str) -> PathBuf {
    let trimmed = raw.trim();
    if trimmed == "~"
        && let Some(home) = std::env::var_os("HOME")
    {
        return PathBuf::from(home);
    }
    if let Some(rest) = trimmed.strip_prefix("~/")
        && let Some(home) = std::env::var_os("HOME")
    {
        return PathBuf::from(home).join(rest);
    }
    PathBuf::from(trimmed)
}

fn html_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}

fn urlencoding_minimal(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}
