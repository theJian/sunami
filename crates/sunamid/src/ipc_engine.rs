use std::collections::HashMap;
use std::ffi::CString;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use async_trait::async_trait;
use sunami_core::engine::{CreateRuntimeParams, DocumentRules, EngineAdapter, FindQuery};
use sunami_proto::{
    BufferId, DevToolsTarget, DevToolsTargetsPayload, EngineEvent, EngineInputEvent, EngineRequest,
    HeadingItem, HeadingsPayload, HintItem, HintsPayload, ProxyConfig, ReaderContent, RuntimeGen,
    SelectionPayload, SleepReadiness, ViewportSpec, read_frame, write_frame,
};
use tokio::io::BufReader;
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{Mutex as AsyncMutex, mpsc, oneshot};

#[derive(Debug)]
pub enum SupervisorEvent {
    Engine(EngineEvent),
    WorkerExited(Option<i32>),
}

/// Tracks active `t=s` POSIX SHM frames so unacknowledged orphans are unlinked cleanly.
#[derive(Debug, Default)]
pub struct ShmTracker {
    entries: Mutex<HashMap<String, (Instant, Option<u64>)>>,
    dup_seq: AtomicU64,
}

impl ShmTracker {
    pub fn track(&self, shm_name: &str) {
        self.entries
            .lock()
            .unwrap()
            .insert(shm_name.to_string(), (Instant::now(), None));
    }

    pub fn assign(&self, name: &str, conn: u64) {
        if let Some(entry) = self.entries.lock().unwrap().get_mut(name) {
            entry.1 = Some(conn);
        }
    }

    pub fn ack(&self, name: &str, conn: u64) -> bool {
        let mut entries = self.entries.lock().unwrap();
        if entries.get(name).is_some_and(|entry| entry.1 == Some(conn)) {
            entries.remove(name);
            return true;
        }
        false
    }

    pub fn discard(&self, name: &str) {
        self.entries.lock().unwrap().remove(name);
        unlink_posix_shm(name);
    }

    pub fn disconnect(&self, conn: u64) {
        self.entries.lock().unwrap().retain(|name, (_, owner)| {
            if *owner != Some(conn) { return true; }
            unlink_posix_shm(name);
            false
        });
    }

    pub fn reap_expired(&self, ttl: Duration) -> usize {
        let now = Instant::now();
        let expired: Vec<String> = {
            let mut map = self.entries.lock().unwrap();
            let keys: Vec<String> = map
                .iter()
                .filter(|(_, (ts, _))| now.saturating_duration_since(*ts) >= ttl)
                .map(|(k, _)| k.clone())
                .collect();
            for k in &keys {
                map.remove(k);
            }
            keys
        };
        for name in &expired {
            unlink_posix_shm(name);
        }
        expired.len()
    }

    /// Duplicates `src_shm` when multiple terminal clients display the same buffer
    /// concurrently, because each Kitty terminal unlinks `t=s` after reading.
    pub fn duplicate_shm(&self, src_shm: &str, byte_len: usize) -> Option<String> {
        if byte_len == 0 {
            return None;
        }
        let c_src = CString::new(src_shm).ok()?;
        let src_fd = unsafe { libc::shm_open(c_src.as_ptr(), libc::O_RDONLY, 0) };
        if src_fd < 0 {
            return None;
        }
        let mut stat: libc::stat = unsafe { std::mem::zeroed() };
        if unsafe { libc::fstat(src_fd, &mut stat) } != 0
            || usize::try_from(stat.st_size).map_or(true, |len| byte_len > len)
        {
            unsafe { libc::close(src_fd); }
            return None;
        }
        let src_ptr = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                byte_len,
                libc::PROT_READ,
                libc::MAP_SHARED,
                src_fd,
                0,
            )
        };
        if src_ptr == libc::MAP_FAILED {
            unsafe { libc::close(src_fd) };
            return None;
        }

        let seq = self.dup_seq.fetch_add(1, Ordering::Relaxed) + 1;
        let dst_name = format!("/snd_{:x}_{:x}", std::process::id(), seq);
        let c_dst = match CString::new(dst_name.as_str()) {
            Ok(c) if dst_name.len() <= 31 => c,
            _ => {
                unsafe {
                    libc::munmap(src_ptr, byte_len);
                    libc::close(src_fd);
                }
                return None;
            }
        };

        unsafe {
            libc::shm_unlink(c_dst.as_ptr());
        }
        let dst_fd = unsafe {
            libc::shm_open(
                c_dst.as_ptr(),
                libc::O_CREAT | libc::O_EXCL | libc::O_RDWR,
                0o600 as libc::c_uint,
            )
        };
        if dst_fd < 0 {
            unsafe {
                libc::munmap(src_ptr, byte_len);
                libc::close(src_fd);
            }
            return None;
        }

        let mut ok = unsafe { libc::ftruncate(dst_fd, byte_len as libc::off_t) } == 0;
        if ok {
            let dst_ptr = unsafe {
                libc::mmap(
                    std::ptr::null_mut(),
                    byte_len,
                    libc::PROT_READ | libc::PROT_WRITE,
                    libc::MAP_SHARED,
                    dst_fd,
                    0,
                )
            };
            if dst_ptr != libc::MAP_FAILED {
                unsafe {
                    std::ptr::copy_nonoverlapping(src_ptr.cast::<u8>(), dst_ptr.cast::<u8>(), byte_len);
                    libc::munmap(dst_ptr, byte_len);
                }
            } else {
                ok = false;
            }
        }

        unsafe {
            libc::close(dst_fd);
            libc::munmap(src_ptr, byte_len);
            libc::close(src_fd);
        }

        if ok {
            self.track(&dst_name);
            Some(dst_name)
        } else {
            unlink_posix_shm(&dst_name);
            None
        }
    }
}

pub fn unlink_posix_shm(name: &str) {
    if let Ok(c_name) = CString::new(name) {
        unsafe {
            libc::shm_unlink(c_name.as_ptr());
        }
    }
}

/// Locates the `engine/` directory containing `dist/main.js` and Electron binary.
pub fn locate_engine_dir() -> Result<PathBuf> {
    if let Ok(env_dir) = std::env::var("SUNAMI_ENGINE_DIR") {
        let p = PathBuf::from(env_dir);
        if p.join("dist/main.js").exists() {
            return Ok(p);
        }
    }
    let mut candidates = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join("engine"));
            candidates.push(dir.join("../engine"));
            candidates.push(dir.join("../../engine"));
        }
    }
    candidates.push(PathBuf::from("engine"));
    candidates.push(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../engine"));
    for c in candidates {
        if c.join("dist/main.js").exists() {
            return Ok(c.canonicalize().unwrap_or(c));
        }
    }
    anyhow::bail!("could not locate sunami-engine directory (expected engine/dist/main.js)")
}

/// Supervised headless Electron OSR worker communicating over NDJSON stdio.
pub struct ElectronEngineAdapter {
    document_rules: Mutex<Arc<DocumentRules>>,
    engine_dir: PathBuf,
    disable_gpu_osr: bool,
    worker_gpu_osr: AtomicBool,
    stdin: AsyncMutex<Option<ChildStdin>>,
    child: AsyncMutex<Option<Child>>,
    pending_rpcs: Mutex<HashMap<u64, oneshot::Sender<Result<serde_json::Value>>>>,
    next_req_id: AtomicU64,
    alive: AtomicBool,
    worker_pid: AtomicU32,
    event_tx: mpsc::UnboundedSender<SupervisorEvent>,
    pub shm_tracker: Arc<ShmTracker>,
}

impl ElectronEngineAdapter {
    pub fn gpu_osr_enabled(&self, configured: bool) -> bool {
        configured && !self.disable_gpu_osr && self.worker_gpu_osr.load(Ordering::Relaxed)
    }

    pub async fn spawn(
        engine_dir: PathBuf,
        disable_gpu_osr: bool,
        event_tx: mpsc::UnboundedSender<SupervisorEvent>,
        shm_tracker: Arc<ShmTracker>,
    ) -> Result<Arc<Self>> {
        let adapter = Arc::new(Self {
            document_rules: Mutex::default(),
            engine_dir,
            disable_gpu_osr,
            worker_gpu_osr: AtomicBool::new(false),
            stdin: AsyncMutex::new(None),
            child: AsyncMutex::new(None),
            pending_rpcs: Mutex::new(HashMap::new()),
            next_req_id: AtomicU64::new(1),
            alive: AtomicBool::new(false),
            worker_pid: AtomicU32::new(0),
            event_tx,
            shm_tracker,
        });
        if let Err(err) = adapter.start_worker().await {
            tracing::warn!("initial worker startup failed: {err}");
            let _ = adapter.event_tx.send(SupervisorEvent::WorkerExited(None));
        }
        Ok(adapter)
    }

    pub async fn start_worker(self: &Arc<Self>) -> Result<()> {
        let electron_bin = resolve_electron_bin(&self.engine_dir)?;
        let entrypoint = self.engine_dir.join("dist/main.js");
        let debug_port = std::net::TcpListener::bind(("127.0.0.1", 0))
            .and_then(|l| l.local_addr().map(|a| a.port()))
            .unwrap_or(0);
        let mut cmd = Command::new(&electron_bin);
        cmd.arg(&entrypoint);
        if debug_port > 0 {
            cmd.arg(format!("--remote-debugging-port={debug_port}"));
            cmd.arg("--remote-debugging-address=127.0.0.1");
        }
        if self.disable_gpu_osr {
            cmd.arg("--disable-gpu-osr");
        }
        cmd.current_dir(&self.engine_dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        let mut child = cmd
            .spawn()
            .with_context(|| format!("failed to spawn Electron worker {}", electron_bin.display()))?;
        let pid = child.id().unwrap_or(0);
        let stdin = child.stdin.take().context("missing Electron stdin")?;
        let stdout = child.stdout.take().context("missing Electron stdout")?;
        let stderr = child.stderr.take();

        *self.stdin.lock().await = Some(stdin);
        *self.child.lock().await = Some(child);
        self.worker_pid.store(pid, Ordering::Relaxed);


        if let Some(err_stream) = stderr {
            tokio::spawn(async move {
                use tokio::io::AsyncBufReadExt;
                let mut reader = BufReader::new(err_stream);
                let mut line = String::new();
                while let Ok(n) = reader.read_line(&mut line).await {
                    if n == 0 {
                        break;
                    }
                    tracing::debug!("[electron] {}", line.trim_end());
                    line.clear();
                }
            });
        }

        let (ready_tx, ready_rx) = oneshot::channel();
        let ready_slot = Arc::new(Mutex::new(Some(ready_tx)));
        let (finished_tx, finished_rx) = oneshot::channel();
        let this = Arc::clone(self);

        tokio::spawn(async move {
            let mut reported_ready = false;
            let mut reader = BufReader::new(stdout);
            let mut scratch = String::new();
            loop {
                match read_frame::<_, EngineEvent>(&mut reader, &mut scratch).await {
                    Ok(Some(evt)) => {
                        match &evt {
                            EngineEvent::EngineReady { pid, gpu_osr, .. } => {
                                let Some(tx) = ready_slot.lock().unwrap().take() else { continue };
                                this.worker_gpu_osr.store(*gpu_osr, Ordering::Relaxed);
                                if tx.send(()).is_err() { break; }
                                reported_ready = true;
                                this.alive.store(true, Ordering::Relaxed);
                                this.worker_pid.store(*pid, Ordering::Relaxed);
                            }
                            EngineEvent::FrameReady { shm_name, .. } => {
                                this.shm_tracker.track(shm_name);
                            }
                            EngineEvent::DocumentPolicyRequested { req_id, url } => {
                                // Navigation is paused. Never wait on BrowserApp or block
                                // the reader that completes outstanding RPCs.
                                let rules = this.document_rules.lock().unwrap().clone();
                                let adapter = Arc::clone(&this);
                                let req_id = *req_id;
                                let url = url.clone();
                                tokio::spawn(async move {
                                    let policy = rules.policy_for(&url);
                                    let mut guard = adapter.stdin.lock().await;
                                    if adapter.worker_pid.load(Ordering::Relaxed) == pid
                                        && let Some(writer) = guard.as_mut()
                                        && let Err(err) = write_frame(writer, &EngineRequest::RespondDocumentPolicy {
                                            req_id, policy,
                                        }).await
                                    {
                                        tracing::warn!("Failed to send document policy: {err}");
                                    }
                                });
                                continue;
                            }
                            EngineEvent::CommandResponse {
                                req_id,
                                ok,
                                payload,
                                error,
                            } => {
                                if let Some(tx) = this.pending_rpcs.lock().unwrap().remove(req_id) {
                                    let res = if *ok {
                                        Ok(payload.clone())
                                    } else {
                                        Err(anyhow::anyhow!(
                                            "{}",
                                            error.as_deref().unwrap_or("engine RPC failed")
                                        ))
                                    };
                                    let _ = tx.send(res);
                                }
                                continue;
                            }
                            _ => {}
                        }
                        let _ = this.event_tx.send(SupervisorEvent::Engine(evt));
                    }
                    Ok(None) => break,
                    Err(err) => {
                        tracing::error!("Electron IPC read error: {err}");
                        break;
                    }
                }
            }

            this.alive.store(false, Ordering::Relaxed);
            this.worker_pid.store(0, Ordering::Relaxed);
            let pending: Vec<_> = this.pending_rpcs.lock().unwrap().drain().collect();
            for (_, tx) in pending {
                let _ = tx.send(Err(anyhow::anyhow!("Electron worker exited")));
            }
            let exit_code = if let Some(mut ch) = this.child.lock().await.take() {
                let _ = ch.start_kill();
                ch.wait().await.ok().and_then(|s| s.code())
            } else {
                None
            };
            if reported_ready {
                let _ = this.event_tx.send(SupervisorEvent::WorkerExited(exit_code));
            }
            let _ = finished_tx.send(());
        });

        match tokio::time::timeout(Duration::from_secs(15), ready_rx).await {
            Ok(Ok(())) => {}
            Ok(Err(_)) => anyhow::bail!("sunami-engine closed before ready"),
            Err(_) => {
                if let Some(child) = self.child.lock().await.as_mut() {
                    let _ = child.start_kill();
                }
                let _ = finished_rx.await;
                anyhow::bail!("timed out waiting for sunami-engine ready signal");
            }
        }
        Ok(())
    }

    pub async fn shutdown(&self) {
        let _ = self.send_only(&EngineRequest::Shutdown).await;
        if let Some(mut ch) = self.child.lock().await.take() {
            let wait = tokio::time::timeout(Duration::from_secs(3), ch.wait()).await;
            if wait.is_err() {
                let _ = ch.kill().await;
            }
        }
        self.alive.store(false, Ordering::Relaxed);
    }

    pub async fn frame_consumed(&self, buffer_id: BufferId, runtime_gen: RuntimeGen, seq: u64) -> Result<()> {
        self.send_only(&EngineRequest::FrameConsumed { buffer_id, runtime_gen, seq }).await
    }

    async fn send_only(&self, req: &EngineRequest) -> Result<()> {
        let mut guard = self.stdin.lock().await;
        let writer = guard
            .as_mut()
            .ok_or_else(|| anyhow::anyhow!("sunami-engine stdin unavailable"))?;
        write_frame(writer, req).await?;
        Ok(())
    }

    async fn send_rpc<F>(&self, build: F) -> Result<serde_json::Value>
    where
        F: FnOnce(u64) -> EngineRequest,
    {
        let req_id = self.next_req_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.pending_rpcs.lock().unwrap().insert(req_id, tx);
        let req = build(req_id);
        if let Err(err) = self.send_only(&req).await {
            self.pending_rpcs.lock().unwrap().remove(&req_id);
            return Err(err);
        }
        tokio::time::timeout(Duration::from_secs(10), rx)
            .await
            .map_err(|_| {
                self.pending_rpcs.lock().unwrap().remove(&req_id);
                anyhow::anyhow!("engine RPC {req_id} timed out")
            })?
            .map_err(|_| anyhow::anyhow!("engine RPC channel dropped"))?
    }
}

fn resolve_electron_bin(engine_dir: &Path) -> Result<PathBuf> {
    let macos_bin = engine_dir
        .join("node_modules/electron/dist/Electron.app/Contents/MacOS/Electron");
    if macos_bin.exists() {
        return Ok(macos_bin);
    }
    let bin_shim = engine_dir.join("node_modules/.bin/electron");
    if bin_shim.exists() {
        return Ok(bin_shim);
    }
    anyhow::bail!(
        "Electron binary not found under {} (run bun install in engine/)",
        engine_dir.display()
    )
}

#[async_trait]
impl EngineAdapter for ElectronEngineAdapter {
    fn set_document_rules(&self, rules: Arc<DocumentRules>) {
        *self.document_rules.lock().unwrap() = rules;
    }

    async fn create_runtime(&self, req: CreateRuntimeParams) -> Result<()> {
        let result = self.send_rpc(|req_id| EngineRequest::CreateRuntime {
            req_id,
            buffer_id: req.buffer_id,
            runtime_gen: req.runtime_gen,
            partition: req.partition,
            permission_profile: req.permission_profile,
            allowed_permissions: req.allowed_permissions,
            url: req.url,
            viewport: req.viewport,
            user_agent: req.user_agent,
            gpu_osr: self.gpu_osr_enabled(req.gpu_osr),
            max_fps: req.max_fps,
            blocker_enabled: req.blocker_enabled,
            no_script_enabled: req.no_script_enabled,
            allow_partial: req.allow_partial,
        })
        .await;
        if let Err(err) = result {
            // A timeout does not tell us whether Electron created the window.
            let _ = self.send_only(&EngineRequest::DestroyRuntime {
                req_id: self.next_req_id.fetch_add(1, Ordering::Relaxed),
                buffer_id: req.buffer_id,
                runtime_gen: req.runtime_gen,
            }).await;
            return Err(err);
        }
        Ok(())
    }

    async fn destroy_runtime(
        &self,
        id: BufferId,
        runtime_gen: RuntimeGen,
    ) -> Result<()> {
        self.send_rpc(|req_id| EngineRequest::DestroyRuntime {
            req_id,
            buffer_id: id,
            runtime_gen,
        })
        .await?;
        Ok(())
    }

    async fn control_download(&self, action: sunami_proto::DownloadAction) -> Result<()> {
        self.send_rpc(|req_id| EngineRequest::ControlDownload { req_id, action }).await?;
        Ok(())
    }

    async fn adopt_popup(&self, popup_id: u64, buffer_id: Option<BufferId>, runtime_gen: RuntimeGen) -> Result<()> {
        self.send_rpc(|req_id| EngineRequest::AdoptPopup { req_id, popup_id, buffer_id, runtime_gen }).await?;
        Ok(())
    }

    async fn release_partition(&self, partition: &str) -> Result<()> {
        self.send_rpc(|req_id| EngineRequest::ReleasePartition { req_id, partition: partition.into() }).await?;
        Ok(())
    }

    async fn navigate(&self, id: BufferId, runtime_gen: RuntimeGen, url: &str) -> Result<()> {
        self.send_only(&EngineRequest::Navigate {
            buffer_id: id,
            runtime_gen,
            url: url.to_string(),
        })
        .await
    }

    async fn history_step(&self, id: BufferId, runtime_gen: RuntimeGen, delta: i32) -> Result<()> {
        self.send_only(&EngineRequest::HistoryStep {
            buffer_id: id,
            runtime_gen,
            delta,
        })
        .await
    }

    async fn reload(
        &self,
        id: BufferId,
        runtime_gen: RuntimeGen,
        ignore_cache: bool,
    ) -> Result<()> {
        self.send_only(&EngineRequest::Reload {
            buffer_id: id,
            runtime_gen,
            ignore_cache,
        })
        .await
    }

    async fn request_full_frame(&self, buffer_id: BufferId, runtime_gen: RuntimeGen) -> Result<()> {
        self.send_only(&EngineRequest::RequestFullFrame { buffer_id, runtime_gen }).await
    }

    async fn resize_viewport(
        &self,
        id: BufferId,
        runtime_gen: RuntimeGen,
        vp: ViewportSpec,
    ) -> Result<()> {
        self.send_only(&EngineRequest::ResizeViewport {
            buffer_id: id,
            runtime_gen,
            viewport: vp,
        })
        .await
    }

    async fn set_painting(
        &self,
        id: BufferId,
        runtime_gen: RuntimeGen,
        enabled: bool,
        allow_partial: bool,
    ) -> Result<()> {
        self.send_only(&EngineRequest::SetPainting {
            buffer_id: id,
            runtime_gen,
            enabled,
            allow_partial,
        })
        .await
    }

    async fn send_input(
        &self,
        id: BufferId,
        runtime_gen: RuntimeGen,
        input: EngineInputEvent,
    ) -> Result<()> {
        self.send_only(&EngineRequest::SendInput {
            buffer_id: id,
            runtime_gen,
            input,
        })
        .await
    }

    async fn insert_text(&self, id: BufferId, runtime_gen: RuntimeGen, text: &str) -> Result<()> {
        self.send_only(&EngineRequest::InsertText {
            buffer_id: id,
            runtime_gen,
            text: text.to_string(),
        })
        .await
    }

    async fn query_hints(
        &self,
        id: BufferId,
        runtime_gen: RuntimeGen,
        chars: &str,
    ) -> Result<Vec<HintItem>> {
        let val = self
            .send_rpc(|req_id| EngineRequest::QueryHints {
                req_id,
                buffer_id: id,
                runtime_gen,
                chars: chars.to_string(),
            })
            .await?;
        let parsed: HintsPayload = serde_json::from_value(val)?;
        Ok(parsed.hints)
    }

    async fn filter_hints(
        &self,
        id: BufferId,
        runtime_gen: RuntimeGen,
        matching_hint_ids: Vec<u32>,
    ) -> Result<()> {
        self.send_only(&EngineRequest::FilterHints {
            buffer_id: id,
            runtime_gen,
            matching_hint_ids,
        })
        .await
    }

    async fn clear_hints(&self, id: BufferId, runtime_gen: RuntimeGen) -> Result<()> {
        self.send_only(&EngineRequest::ClearHints {
            buffer_id: id,
            runtime_gen,
        })
        .await
    }

    async fn click_hint(
        &self,
        id: BufferId,
        runtime_gen: RuntimeGen,
        hint_id: u32,
        new_tab: bool,
    ) -> Result<()> {
        self.send_only(&EngineRequest::ClickHint {
            buffer_id: id,
            runtime_gen,
            hint_id,
            new_tab,
        })
        .await
    }

    async fn query_headings(
        &self,
        id: BufferId,
        runtime_gen: RuntimeGen,
    ) -> Result<Vec<HeadingItem>> {
        let val = self
            .send_rpc(|req_id| EngineRequest::QueryHeadings {
                req_id,
                buffer_id: id,
                runtime_gen,
            })
            .await?;
        let parsed: HeadingsPayload = serde_json::from_value(val)?;
        Ok(parsed.headings)
    }

    async fn query_selection(
        &self,
        id: BufferId,
        runtime_gen: RuntimeGen,
    ) -> Result<String> {
        let val = self
            .send_rpc(|req_id| EngineRequest::QuerySelection {
                req_id,
                buffer_id: id,
                runtime_gen,
            })
            .await?;
        let parsed: SelectionPayload = serde_json::from_value(val)?;
        Ok(parsed.text)
    }

    async fn scroll_to_y(&self, id: BufferId, runtime_gen: RuntimeGen, y_px: f64) -> Result<()> {
        self.send_only(&EngineRequest::ScrollToY {
            buffer_id: id,
            runtime_gen,
            y_px,
        })
        .await
    }

    async fn scroll_by(
        &self,
        id: BufferId,
        runtime_gen: RuntimeGen,
        dx: f64,
        dy: f64,
    ) -> Result<()> {
        self.send_only(&EngineRequest::ScrollBy {
            buffer_id: id,
            runtime_gen,
            dx,
            dy,
        })
        .await
    }

    async fn extract_reader(&self, id: BufferId, runtime_gen: RuntimeGen) -> Result<ReaderContent> {
        let val = self
            .send_rpc(|req_id| EngineRequest::ExtractReader {
                req_id,
                buffer_id: id,
                runtime_gen,
            })
            .await?;
        Ok(serde_json::from_value(val)?)
    }

    async fn set_zoom(&self, id: BufferId, runtime_gen: RuntimeGen, factor: f64) -> Result<()> {
        self.send_only(&EngineRequest::SetZoom {
            buffer_id: id,
            runtime_gen,
            factor,
        })
        .await
    }

    async fn find_in_page(
        &self,
        id: BufferId,
        runtime_gen: RuntimeGen,
        query: FindQuery,
    ) -> Result<()> {
        self.send_only(&EngineRequest::FindInPage {
            buffer_id: id,
            runtime_gen,
            text: query.text,
            forward: query.forward,
            match_case: query.match_case,
            find_next: query.find_next,
            stop: query.stop,
        })
        .await
    }

    async fn execute_script(
        &self,
        id: BufferId,
        runtime_gen: RuntimeGen,
        js: &str,
    ) -> Result<serde_json::Value> {
        self.send_rpc(|req_id| EngineRequest::ExecuteScript {
            req_id,
            buffer_id: id,
            runtime_gen,
            js: js.to_string(),
        })
        .await
    }

    async fn insert_css(&self, id: BufferId, runtime_gen: RuntimeGen, css: &str) -> Result<String> {
        let val = self
            .send_rpc(|req_id| EngineRequest::InsertCss {
                req_id,
                buffer_id: id,
                runtime_gen,
                css: css.to_string(),
            })
            .await?;
        let key = val
            .get("css_key")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow::anyhow!("missing css_key in insert_css reply"))?;
        Ok(key.to_string())
    }

    async fn remove_css(&self, id: BufferId, runtime_gen: RuntimeGen, css_key: &str) -> Result<()> {
        self.send_rpc(|req_id| EngineRequest::RemoveCss {
            req_id,
            buffer_id: id,
            runtime_gen,
            css_key: css_key.to_string(),
        })
        .await?;
        Ok(())
    }

    async fn set_partition_proxy(&self, partition: &str, config: ProxyConfig) -> Result<()> {
        self.send_rpc(|req_id| EngineRequest::SetPartitionProxy {
            req_id,
            partition: partition.to_string(),
            config,
        })
        .await?;
        Ok(())
    }

    async fn set_no_script(&self, id: BufferId, runtime_gen: RuntimeGen, enabled: bool) -> Result<()> {
        self.send_only(&EngineRequest::SetNoScript {
            buffer_id: id,
            runtime_gen,
            enabled,
        })
        .await
    }

    async fn update_blocker_rules(&self, rules: Vec<String>) -> Result<()> {
        self.send_only(&EngineRequest::UpdateBlockerRules { rules })
            .await
    }

    async fn set_blocker_enabled(&self, buffer_id: BufferId, runtime_gen: RuntimeGen, enabled: bool) -> Result<()> {
        self.send_only(&EngineRequest::SetBlockerEnabled {
            buffer_id,
            runtime_gen,
            enabled,
        })
        .await
    }

    async fn respond_permission(&self, req_id: u64, allow: bool, remember: bool) -> Result<()> {
        self.send_only(&EngineRequest::RespondPermission { req_id, allow, remember })
            .await
    }

    async fn respond_dialog(
        &self,
        req_id: u64,
        accept: bool,
        prompt_text: Option<String>,
    ) -> Result<()> {
        self.send_only(&EngineRequest::RespondDialog {
            req_id,
            accept,
            prompt_text,
        })
        .await
    }

    async fn respond_file_chooser(&self, req_id: u64, files: Vec<PathBuf>) -> Result<()> {
        self.send_only(&EngineRequest::RespondFileChooser { req_id, files })
            .await
    }

    async fn set_devtools_theme(&self, buffer_id: BufferId, runtime_gen: RuntimeGen, dark: bool) -> Result<()> {
        self.send_rpc(|req_id| EngineRequest::SetDevToolsTheme {
            req_id, buffer_id, runtime_gen, dark,
        }).await?;
        Ok(())
    }

    async fn create_devtools(&self, inspector: sunami_proto::InspectorSpec) -> Result<()> {
        self.send_rpc(|req_id| EngineRequest::CreateDevTools { req_id, inspector }).await?;
        Ok(())
    }

    async fn list_devtools_targets(&self) -> Result<Vec<DevToolsTarget>> {
        let val = self
            .send_rpc(|req_id| EngineRequest::ListDevToolsTargets { req_id })
            .await?;
        let parsed: DevToolsTargetsPayload = serde_json::from_value(val)?;
        Ok(parsed.targets)
    }

    async fn query_sleep_readiness(
        &self,
        id: BufferId,
        runtime_gen: RuntimeGen,
    ) -> Result<SleepReadiness> {
        let val = self
            .send_rpc(|req_id| EngineRequest::QuerySleepReadiness {
                req_id,
                buffer_id: id,
                runtime_gen,
            })
            .await?;
        Ok(serde_json::from_value(val)?)
    }

    fn is_alive(&self) -> bool {
        self.alive.load(Ordering::Relaxed)
    }

    fn worker_pid(&self) -> Option<u32> {
        let p = self.worker_pid.load(Ordering::Relaxed);
        (p > 0).then_some(p)
    }
}
