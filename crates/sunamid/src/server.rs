use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use chrono::Utc;
use sunami_core::app::{AppEffect, BrowserApp, HintQuery};
use sunami_core::engine::EngineAdapter;
use sunami_core::pane::PaneTarget;
use sunami_core::storage::SqliteStore;
use sunami_proto::{
    BufferId, ClientRequest, DaemonEvent, PROTOCOL_VERSION, RuntimeGen, WindowId, read_frame, write_frame,
};
use tokio::io::BufReader;
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::mpsc;

use crate::ipc_engine::{ElectronEngineAdapter, ShmTracker, SupervisorEvent};
use crate::ssh::SshTunnelManager;

pub struct DaemonPaths {
    pub socket_path: PathBuf,
    pub lock_path: PathBuf,
    pub data_dir: PathBuf,
    pub config_dir: PathBuf,
}

enum ServerMsg {
    ClientConnected {
        conn_id: u64,
        tx: mpsc::UnboundedSender<DaemonEvent>,
    },
    ClientRequest {
        conn_id: u64,
        req: ClientRequest,
    },
    ClientDisconnected {
        conn_id: u64,
    },
    Supervisor(SupervisorEvent),
    HintsReady(HintQuery, Result<Vec<sunami_proto::HintItem>>),
    RefreshFrame { conn: u64, buffer: BufferId, generation: RuntimeGen },
    ResumeEngine,
    ReconnectSsh(WindowId),
    IdleSweepTick,
    DebouncedSaveTick,
    ReapShmTick,
    SignalShutdown,
}

struct ClientHandle {
    frames: FrameBudget,
    window_id: Option<WindowId>,
    tx: mpsc::UnboundedSender<DaemonEvent>,
}

const MAX_VIEWER_FRAMES: usize = 3;
const MAX_VIEWER_BYTES: usize = 64 * 1024 * 1024;

#[derive(Default)]
struct FrameBudget {
    deferred_count: u64,
    outstanding: HashMap<String, (BufferId, RuntimeGen, usize)>,
    missing: HashMap<BufferId, RuntimeGen>,
    deferred: HashSet<BufferId>,
}

impl FrameBudget {
    fn can_send(&mut self, id: BufferId, generation: RuntimeGen, bytes: usize, patch: bool) -> bool {
        if patch && self.missing.get(&id) == Some(&generation) {
            return false;
        }
        // Allow one oversized surface on its own, otherwise a large monitor
        // could never receive a base image.
        let used = self.outstanding.values().map(|(_, _, bytes)| *bytes).sum::<usize>();
        if self.outstanding.len() >= MAX_VIEWER_FRAMES
            || (used != 0 && used.saturating_add(bytes) > MAX_VIEWER_BYTES)
        {
            self.missing.insert(id, generation);
            self.deferred.insert(id);
            self.deferred_count += 1;
            return false;
        }
        true
    }

    fn acknowledge(&mut self, name: &str, expired: bool, conn: u64, tx: &mpsc::UnboundedSender<ServerMsg>) {
        let Some((buffer, generation, _)) = self.outstanding.remove(name) else { return };
        if expired {
            self.missing.insert(buffer, generation);
            self.deferred.insert(buffer);
        }
        for buffer in self.deferred.drain() {
            if let Some(&generation) = self.missing.get(&buffer) {
                let _ = tx.send(ServerMsg::RefreshFrame { conn, buffer, generation });
            }
        }
    }
}

/// Acquires advisory flock on `lock_path`, binds `0600` Unix socket, and runs daemon loop.
pub async fn run_daemon_server<E: EngineAdapter + 'static>(
    paths: DaemonPaths,
    engine: Arc<E>,
    mut engine_rx: mpsc::UnboundedReceiver<SupervisorEvent>,
    shm_tracker: Arc<ShmTracker>,
    restart_electron: Option<Arc<ElectronEngineAdapter>>,
) -> Result<()> {
    if let Some(parent) = paths.socket_path.parent() {
        fs::create_dir_all(parent)?;
        fs::set_permissions(parent, fs::Permissions::from_mode(0o700))?;
    }
    fs::create_dir_all(&paths.data_dir)?;
    fs::create_dir_all(&paths.config_dir)?;

    let _lock_file = acquire_daemon_lock(&paths.lock_path)?;
    if paths.socket_path.exists() {
        let _ = fs::remove_file(&paths.socket_path);
    }

    let listener = UnixListener::bind(&paths.socket_path)
        .with_context(|| format!("failed to bind {}", paths.socket_path.display()))?;
    fs::set_permissions(&paths.socket_path, fs::Permissions::from_mode(0o600))?;

    let sqlite = SqliteStore::open(&paths.data_dir.join("sunami.db"))?;
    let mut app = BrowserApp::new(
        Arc::clone(&engine),
        paths.config_dir.clone(),
        paths.data_dir.clone(),
        sqlite,
    )?;

    let (msg_tx, mut msg_rx) = mpsc::unbounded_channel::<ServerMsg>();
    let (saves, mut snapshots) = tokio::sync::watch::channel(None::<Arc<sunami_core::session::SessionSnapshot>>);
    let store = app.session_store.clone();
    let writer = tokio::spawn(async move {
        // Serialize writes and keep only the newest snapshot while fsync is pending.
        while snapshots.changed().await.is_ok() {
            let Some(snapshot) = snapshots.borrow_and_update().clone() else { continue };
            let store = store.clone();
            match tokio::task::spawn_blocking(move || store.save(&snapshot)).await {
                Ok(Ok(())) => {}
                Ok(Err(err)) => tracing::error!("could not save session: {err}"),
                Err(err) => tracing::error!("session writer failed: {err}"),
            }
        }
    });

    let eng_fwd_tx = msg_tx.clone();
    tokio::spawn(async move {
        while let Some(ev) = engine_rx.recv().await {
            if eng_fwd_tx.send(ServerMsg::Supervisor(ev)).is_err() {
                break;
            }
        }
    });

    let idle_secs = app.config.general.sleep_after_seconds.clamp(1, 60);
    let timer_tx = msg_tx.clone();
    tokio::spawn(async move {
        let idle_period = Duration::from_secs(idle_secs);
        let mut idle_tick =
            tokio::time::interval_at(tokio::time::Instant::now() + idle_period, idle_period);
        idle_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut shm_tick = tokio::time::interval(Duration::from_secs(2));
        loop {
            tokio::select! {
                _ = idle_tick.tick() => {
                    if timer_tx.send(ServerMsg::IdleSweepTick).is_err() { break; }
                }
                _ = shm_tick.tick() => {
                    if timer_tx.send(ServerMsg::ReapShmTick).is_err() { break; }
                }
            }
        }
    });

    let accept_tx = msg_tx.clone();
    tokio::spawn(async move {
        let mut next_conn_id = 1u64;
        while let Ok((stream, _)) = listener.accept().await {
            let conn_id = next_conn_id;
            next_conn_id += 1;
            spawn_client_connection(conn_id, stream, accept_tx.clone());
        }
    });

    let sig_tx = msg_tx.clone();
    tokio::spawn(async move {
        let mut sigterm =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok();
        let ctrl_c = tokio::signal::ctrl_c();
        tokio::select! {
            _ = ctrl_c => {}
            _ = async {
                if let Some(s) = &mut sigterm {
                    s.recv().await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => {}
        }
        let _ = sig_tx.send(ServerMsg::SignalShutdown);
    });

    let mut clients: HashMap<u64, ClientHandle> = HashMap::new();
    let mut window_to_conn: HashMap<WindowId, u64> = HashMap::new();
    let mut ssh_mgr = SshTunnelManager::default();
    let mut save_pending = false;
    let mut worker_restart_attempts = 0u32;
    let mut ready_since = None::<tokio::time::Instant>;
    let mut recovery_paused = false;
    let mut restart_task = None::<tokio::task::JoinHandle<()>>;

    while let Some(msg) = msg_rx.recv().await {
        app.invalidate_inactive_hints();
        match msg {
            ServerMsg::HintsReady(query, result) => {
                match app.finish_hint_query(query, result).await {
                    Ok(eff) => {
                        dispatch_effects(eff, &mut app, &mut clients, &mut window_to_conn,
                            &shm_tracker, &mut save_pending, &msg_tx);
                    }
                    Err(err) => tracing::warn!("could not finish hint action: {err}"),
                }
            }
            ServerMsg::ClientConnected { conn_id, tx } => {
                clients.insert(
                    conn_id,
                    ClientHandle {
                        frames: FrameBudget::default(),
                        window_id: None,
                        tx,
                    },
                );
            }
            ServerMsg::ClientRequest { conn_id, req } => match req {
                ClientRequest::Hello { protocol_version } => {
                    if let Some(ch) = clients.get(&conn_id) {
                        if protocol_version != PROTOCOL_VERSION {
                            let _ = ch.tx.send(DaemonEvent::Error {
                                message: format!(
                                    "protocol mismatch: client {protocol_version}, daemon {PROTOCOL_VERSION}"
                                ),
                            });
                        } else {
                            let _ = ch.tx.send(DaemonEvent::HelloAck {
                                protocol_version: PROTOCOL_VERSION,
                                daemon_pid: std::process::id(),
                            });
                        }
                    }
                }
                ClientRequest::AttachWindow {
                    cols,
                    rows,
                    cell_w,
                    cell_h,
                    dpr,
                    initial_urls,
                    context,
                    ssh_host,
                    supports_patches,
                } => {
                    if clients.get(&conn_id).and_then(|ch| ch.window_id).is_some() {
                        send_client_error(&clients, conn_id, "Window already attached".into());
                        continue;
                    }
                    let ssh_partition = ssh_host.as_ref().map(|_| context.partition_name());
                    if let Some(host) = ssh_host.as_deref() {
                        let part = context.partition_name();
                        match ssh_mgr
                            .ensure_tunnel(host, &part)
                            .await
                        {
                            Ok(proxy_cfg) => {
                                if let Err(err) =
                                    engine.set_partition_proxy(&part, proxy_cfg).await
                                {
                                    if !app.buffers.values().any(|b| b.context.partition_name() == part) {
                                        ssh_mgr.close_partition(&part).await;
                                    }
                                    send_client_error(&clients, conn_id, format!("{err}"));
                                    continue;
                                }
                                app.unrouted_partitions.remove(&part);
                            }
                            Err(err) => {
                                send_client_error(&clients, conn_id, format!("{err}"));
                                continue;
                            }
                        }
                    }
                    match app
                        .attach_window(
                            cols,
                            rows,
                            cell_w,
                            cell_h,
                            dpr,
                            initial_urls,
                            context,
                            ssh_host,
                            supports_patches,
                        )
                        .await
                    {
                        Ok((wid, snap)) => {
                            if let Some(ch) = clients.get_mut(&conn_id) {
                                ch.window_id = Some(wid);
                                let _ = ch.tx.send(DaemonEvent::WindowAttached {
                                    window_id: wid,
                                    snapshot: snap,
                                });
                            }
                            window_to_conn.insert(wid, conn_id);
                            schedule_debounced_save(&mut save_pending, &msg_tx);
                        }
                        Err(err) => {
                            if let Some(part) = ssh_partition
                                && !app.buffers.values().any(|b| b.context.partition_name() == part)
                            {
                                ssh_mgr.close_partition(&part).await;
                                let _ = engine.release_partition(&part).await;
                            }
                            send_client_error(&clients, conn_id, format!("{err}"));
                        }
                    }
                }
                ClientRequest::DetachWindow => {
                    if let Some(wid) = clients.get_mut(&conn_id).and_then(|c| c.window_id.take()) {
                        window_to_conn.remove(&wid);
                        let _ = app.detach_window(wid).await;
                    }
                }
                ClientRequest::ResizeWindow {
                    cols,
                    rows,
                    cell_w,
                    cell_h,
                    dpr,
                } => {
                    if let Some(wid) = clients.get(&conn_id).and_then(|c| c.window_id)
                        && let Ok(eff) = app
                            .resize_window(wid, cols, rows, cell_w, cell_h, dpr)
                            .await
                    {
                        dispatch_effects(
                            eff,
                            &mut app,
                            &mut clients,
                            &mut window_to_conn,
                            &shm_tracker,
                            &mut save_pending,
                            &msg_tx,
                        );
                    }
                }
                ClientRequest::TerminalBackground { host, dark } => {
                    if let Some(wid) = clients.get(&conn_id).and_then(|c| c.window_id)
                        && let Some(generation) = app.take_theme_probe(wid, host)
                    {
                        let engine = app.engine.clone();
                        tokio::spawn(async move {
                            if let Err(err) = engine.set_devtools_theme(host, generation, dark).await {
                                tracing::warn!("DevTools theme update failed: {err}");
                            }
                        });
                    }
                }
                ClientRequest::KeyInput(key) => {
                    if let Some(wid) = clients.get(&conn_id).and_then(|c| c.window_id) {
                        match app.handle_key_input(wid, key).await {
                            Ok(eff) => {
                                if dispatch_effects(
                                    eff,
                                    &mut app,
                                    &mut clients,
                                    &mut window_to_conn,
                                    &shm_tracker,
                                    &mut save_pending,
                                    &msg_tx,
                                ) {
                                    break;
                                }
                            }
                            Err(err) => send_client_error(&clients, conn_id, format!("{err}")),
                        }
                    }
                }
                ClientRequest::TextInput { text } => {
                    if let Some(wid) = clients.get(&conn_id).and_then(|c| c.window_id) {
                        match app.handle_text_input(wid, text).await {
                            Ok(eff) => {
                                if dispatch_effects(
                                    eff,
                                    &mut app,
                                    &mut clients,
                                    &mut window_to_conn,
                                    &shm_tracker,
                                    &mut save_pending,
                                    &msg_tx,
                                ) {
                                    break;
                                }
                            }
                            Err(err) => send_client_error(&clients, conn_id, format!("{err}")),
                        }
                    }
                }
                ClientRequest::MouseInput(mouse) => {
                    if let Some(wid) = clients.get(&conn_id).and_then(|c| c.window_id)
                        && let Ok(eff) = app.handle_mouse_input(wid, mouse).await
                    {
                        dispatch_effects(
                            eff,
                            &mut app,
                            &mut clients,
                            &mut window_to_conn,
                            &shm_tracker,
                            &mut save_pending,
                            &msg_tx,
                        );
                    }
                }
                ClientRequest::FocusChanged { focused } => {
                    if let Some(wid) = clients.get(&conn_id).and_then(|c| c.window_id)
                        && let Err(err) = app.focus_window(wid, focused).await
                    {
                        send_client_error(&clients, conn_id, err.to_string());
                    }
                }
                ClientRequest::OpenUrls {
                    urls,
                    context,
                    background,
                } => match if let Some(wid) = clients.get(&conn_id).and_then(|c| c.window_id) {
                    app.open_urls_at((!background).then_some(wid), urls, context).await
                } else {
                    app.open_urls(urls, context, background).await
                } {
                    Ok((ids, eff)) => {
                        if let Some(ch) = clients.get(&conn_id) {
                            let _ = ch.tx.send(DaemonEvent::CommandResult {
                                ok: true,
                                message: format!("Opened {} buffer(s)", ids.len()),
                                data: Some(serde_json::json!({
                                    "buffer_ids": ids.iter().map(|i| i.0).collect::<Vec<_>>()
                                })),
                            });
                        }
                        dispatch_effects(
                            eff,
                            &mut app,
                            &mut clients,
                            &mut window_to_conn,
                            &shm_tracker,
                            &mut save_pending,
                            &msg_tx,
                        );
                    }
                    Err(err) => send_client_error(&clients, conn_id, format!("{err}")),
                },
                ClientRequest::RunCommand {
                    command,
                    args,
                    buffer_id,
                } => {
                    let wid = clients.get(&conn_id).and_then(|c| c.window_id);
                    match app.run_named_command(wid, buffer_id, &command, &args).await {
                        Ok((ok, message, data, eff)) => {
                            if let Some(ch) = clients.get(&conn_id) {
                                let _ = ch.tx.send(DaemonEvent::CommandResult {
                                    ok,
                                    message,
                                    data,
                                });
                            }
                            if dispatch_effects(
                                eff,
                                &mut app,
                                &mut clients,
                                &mut window_to_conn,
                                &shm_tracker,
                                &mut save_pending,
                                &msg_tx,
                            ) {
                                break;
                            }
                        }
                        Err(err) => send_client_error(&clients, conn_id, format!("{err}")),
                    }
                }
                ClientRequest::DaemonStatus => {
                    let live_runtimes = app
                        .buffers
                        .values()
                        .filter(|b| b.active_runtime.is_some())
                        .count();
                    if let Some(ch) = clients.get(&conn_id) {
                        let _ = ch.tx.send(DaemonEvent::DaemonStatusResult {
                            pid: std::process::id(),
                            engine_pid: engine.worker_pid(),
                            engine_alive: engine.is_alive(),
                            gpu_osr: engine.is_alive() && restart_electron.as_ref()
                                .is_some_and(|el| el.gpu_osr_enabled(app.config.general.gpu_osr)),
                            recovery_paused,
                            buffers: app.buffers.len(),
                            live_runtimes,
                            frames_in_flight: clients.values().map(|c| c.frames.outstanding.len()).sum(),
                            frame_bytes_in_flight: clients.values().flat_map(|c| c.frames.outstanding.values())
                                .map(|(_, _, bytes)| bytes).sum(),
                            frames_deferred: clients.values().map(|c| c.frames.deferred_count).sum(),
                            windows: app.windows.len(),
                            ssh_tunnels: ssh_mgr.count(),
                        });
                    }
                }
                ClientRequest::DaemonStop => {
                    if let Some(ch) = clients.get(&conn_id) {
                        let _ = ch.tx.send(DaemonEvent::CommandResult {
                            ok: true,
                            message: "Stopping sunamid".to_string(),
                            data: None,
                        });
                    }
                    break;
                }
                ClientRequest::ListBuffers => {
                    if let Some(ch) = clients.get(&conn_id) {
                        let _ = ch.tx.send(DaemonEvent::BufferList {
                            buffers: app.list_buffers(),
                        });
                    }
                }
                ClientRequest::RefreshFrame { buffer_id } => {
                    if let Some(ch) = clients.get_mut(&conn_id)
                        && let Some(generation) = app.buffers.get(&buffer_id).and_then(|b| b.active_runtime)
                    {
                        ch.frames.missing.insert(buffer_id, generation);
                        let _ = msg_tx.send(ServerMsg::RefreshFrame { conn: conn_id, buffer: buffer_id, generation });
                    }
                }
                ClientRequest::AckFrame { shm_name, .. } => {
                    if let Some(ch) = clients.get_mut(&conn_id) {
                        let expired = !shm_tracker.ack(&shm_name, conn_id);
                        ch.frames.acknowledge(&shm_name, expired, conn_id, &msg_tx);
                    }
                }
            },
            ServerMsg::ClientDisconnected { conn_id } => {
                shm_tracker.disconnect(conn_id);
                if let Some(ch) = clients.remove(&conn_id)
                    && let Some(wid) = ch.window_id
                {
                    window_to_conn.remove(&wid);
                    let _ = app.detach_window(wid).await;
                }
            }
            ServerMsg::Supervisor(SupervisorEvent::Engine(evt)) => {
                if let sunami_proto::EngineEvent::FrameReady { buffer_id, runtime_gen, seq, shm_name, .. } = &evt {
                    if let Some(el) = &restart_electron {
                        let _ = el.frame_consumed(*buffer_id, *runtime_gen, *seq).await;
                    }
                    if !app.buffers.get(buffer_id).is_some_and(|b| b.accept_event(*runtime_gen)) {
                        shm_tracker.discard(shm_name);
                        continue;
                    }
                }
                if matches!(&evt, sunami_proto::EngineEvent::EngineReady { .. }) {
                    ready_since = Some(tokio::time::Instant::now());
                    if engine.is_alive() {
                        let _ = app.sync_blocklists().await;
                    }
                    if app.engine_recovering && engine.is_alive() {
                        for (part, proxy) in ssh_mgr.active_routes() {
                            match engine.set_partition_proxy(part, proxy).await {
                                Ok(()) => { app.unrouted_partitions.remove(part); }
                                Err(err) => tracing::warn!("could not restore proxy for {part}: {err}"),
                            }
                        }
                        app.engine_recovering = false;
                        for win in app.windows.values_mut() {
                            win.echo_message = Some("Engine restored".into());
                        }
                        if let Err(err) = app.reload_visible_suspended_buffers().await {
                            tracing::warn!("could not restore visible buffers: {err}");
                        }
                        for wid in app.windows.keys().copied().collect::<Vec<_>>() {
                            push_render_snapshot(&mut app, wid, &clients, &window_to_conn);
                        }
                    }
                }
                if let Ok(eff) = app.handle_engine_event(evt).await {
                    dispatch_effects(
                        eff,
                        &mut app,
                        &mut clients,
                        &mut window_to_conn,
                        &shm_tracker,
                        &mut save_pending,
                        &msg_tx,
                    );
                }
            }
            ServerMsg::Supervisor(SupervisorEvent::WorkerExited(code)) => {
                tracing::warn!("sunami-engine exited ({code:?})");
                let eff = app.handle_engine_worker_exit().await;
                dispatch_effects(
                    eff,
                    &mut app,
                    &mut clients,
                    &mut window_to_conn,
                    &shm_tracker,
                    &mut save_pending,
                    &msg_tx,
                );
                if ready_since.take().is_some_and(|t| t.elapsed() >= Duration::from_secs(30)) {
                    worker_restart_attempts = 0;
                }
                if let Some(el) = &restart_electron {
                    if worker_restart_attempts < 3 {
                        let delay = Duration::from_millis(200 * 3u64.pow(worker_restart_attempts));
                        worker_restart_attempts += 1;
                        restart_task = Some(start_worker_after(delay, el.clone(), msg_tx.clone()));
                    } else {
                        recovery_paused = true;
                        for win in app.windows.values_mut() {
                            win.echo_message = Some("Engine recovery paused. Run reload-engine to retry.".into());
                        }
                        for wid in app.windows.keys().copied().collect::<Vec<_>>() {
                            push_render_snapshot(&mut app, wid, &clients, &window_to_conn);
                        }
                    }
                }
            }
            ServerMsg::RefreshFrame { conn, buffer, generation } => {
                let Some(ch) = clients.get_mut(&conn) else { continue };
                if ch.frames.missing.get(&buffer) != Some(&generation) { continue; }
                let visible = ch.window_id.and_then(|wid| app.windows.get(&wid)).is_some_and(|win|
                    win.pane_tree.root.leaves().iter().any(|leaf| leaf.target == PaneTarget::WebBuffer(buffer)));
                if visible && app.buffers.get(&buffer).is_some_and(|b| b.active_runtime == Some(generation)) {
                    let _ = engine.request_full_frame(buffer, generation).await;
                } else {
                    ch.frames.missing.remove(&buffer);
                }
            }
            ServerMsg::ResumeEngine => {
                if recovery_paused && let Some(el) = &restart_electron {
                    recovery_paused = false;
                    worker_restart_attempts = 0;
                    restart_task = Some(start_worker_after(Duration::ZERO, el.clone(), msg_tx.clone()));
                }
            }
            ServerMsg::ReconnectSsh(wid) => {
                let Some(window) = app.windows.get(&wid) else { continue };
                let Some(host) = window.ssh_host.clone() else {
                    app.windows.get_mut(&wid).unwrap().echo_message = Some("This window has no SSH tunnel".into());
                    push_render_snapshot(&mut app, wid, &clients, &window_to_conn);
                    continue;
                };
                let part = window.default_context.partition_name();
                let result = async {
                    let proxy = ssh_mgr.ensure_tunnel(&host, &part).await?;
                    engine.set_partition_proxy(&part, proxy).await
                }.await;
                if result.is_ok() && app.unrouted_partitions.remove(&part) {
                    let _ = app.reload_visible_suspended_buffers().await;
                }
                let message = match &result {
                    Ok(_) => "SSH tunnel reconnected".to_owned(),
                    Err(err) => format!("SSH reconnect failed: {err}"),
                };
                update_ssh_status(&mut app, &clients, &window_to_conn, &part, result.is_err(), &message);
            }
            ServerMsg::IdleSweepTick => {
                let _ = app.run_idle_sleep_sweep(Utc::now().timestamp()).await;
            }
            ServerMsg::DebouncedSaveTick => {
                if save_pending {
                    save_pending = false;
                    saves.send_replace(Some(Arc::new(app.session_snapshot())));
                }
            }
            ServerMsg::ReapShmTick => {
                for partition in ssh_mgr.reap_exited() {
                    app.unrouted_partitions.insert(partition.clone());
                    update_ssh_status(&mut app, &clients, &window_to_conn, &partition, true, "SSH tunnel disconnected");
                }
                let _ = shm_tracker.reap_expired(Duration::from_secs(4));
            }
            ServerMsg::SignalShutdown => break,
        }
        for (wid, cursor) in app.sync_pointers().await {
            if let Some(ch) = window_to_conn.get(&wid).and_then(|c| clients.get(c)) {
                let _ = ch.tx.send(DaemonEvent::SetPointerShape { cursor });
            }
        }
        for part in app.take_released_ssh_partitions() {
            ssh_mgr.close_partition(&part).await;
            // A surviving window must reconnect before creating another runtime.
            if app.windows.values().any(|w| w.default_context.partition_name() == part) {
                app.unrouted_partitions.insert(part.clone());
                update_ssh_status(&mut app, &clients, &window_to_conn, &part, true, "SSH tunnel closed");
            } else {
                app.unrouted_partitions.remove(&part);
            }
        }
    }

    saves.send_replace(Some(Arc::new(app.session_snapshot())));
    drop(saves);
    if let Err(err) = writer.await {
        tracing::error!("session writer failed: {err}");
    }
    if let Some(task) = restart_task {
        task.abort();
        let _ = task.await;
    }
    ssh_mgr.shutdown_all().await;
    if let Some(el) = restart_electron {
        el.shutdown().await;
    }
    for ch in clients.values() {
        let _ = ch.tx.send(DaemonEvent::Shutdown {
            reason: "sunamid shutting down".to_string(),
        });
    }
    shm_tracker.reap_expired(Duration::ZERO);
    if paths.socket_path.exists() {
        let _ = fs::remove_file(&paths.socket_path);
    }
    Ok(())
}

fn start_worker_after(
    delay: Duration,
    engine: Arc<ElectronEngineAdapter>,
    tx: mpsc::UnboundedSender<ServerMsg>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        tokio::time::sleep(delay).await;
        if let Err(err) = engine.start_worker().await {
            tracing::warn!("worker startup failed: {err}");
            let _ = tx.send(ServerMsg::Supervisor(SupervisorEvent::WorkerExited(None)));
        }
    })
}

fn spawn_client_connection(
    conn_id: u64,
    stream: UnixStream,
    msg_tx: mpsc::UnboundedSender<ServerMsg>,
) {
    let (read_half, mut write_half) = stream.into_split();
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<DaemonEvent>();
    let _ = msg_tx.send(ServerMsg::ClientConnected { conn_id, tx: out_tx });

    tokio::spawn(async move {
        while let Some(ev) = out_rx.recv().await {
            if write_frame(&mut write_half, &ev).await.is_err() {
                break;
            }
        }
    });

    tokio::spawn(async move {
        let mut reader = BufReader::new(read_half);
        let mut scratch = String::new();
        loop {
            match read_frame::<_, ClientRequest>(&mut reader, &mut scratch).await {
                Ok(Some(req)) => {
                    if msg_tx
                        .send(ServerMsg::ClientRequest { conn_id, req })
                        .is_err()
                    {
                        break;
                    }
                }
                Ok(None) | Err(_) => break,
            }
        }
        let _ = msg_tx.send(ServerMsg::ClientDisconnected { conn_id });
    });
}

fn dispatch_effects<E: EngineAdapter + 'static>(
    effects: Vec<AppEffect>,
    app: &mut BrowserApp<E>,
    clients: &mut HashMap<u64, ClientHandle>,
    window_to_conn: &mut HashMap<WindowId, u64>,
    shm_tracker: &ShmTracker,
    save_pending: &mut bool,
    msg_tx: &mpsc::UnboundedSender<ServerMsg>,
) -> bool {
    let mut should_shutdown = false;
    let mut rendered_windows = Vec::new();

    for eff in effects {
        match eff {
            AppEffect::QueryBackground { window_id, host } => {
                if let Some(ch) = window_to_conn.get(&window_id).and_then(|id| clients.get(id)) {
                    let _ = ch.tx.send(DaemonEvent::QueryBackground { host });
                }
            }
            AppEffect::QueryHints(query) => {
                let engine = app.engine.clone();
                let tx = msg_tx.clone();
                tokio::spawn(async move {
                    let result = engine.query_hints(query.buffer, query.generation, &query.characters).await;
                    let _ = tx.send(ServerMsg::HintsReady(query, result));
                });
            }
            AppEffect::RenderWindow(wid) => {
                if !rendered_windows.contains(&wid) {
                    rendered_windows.push(wid);
                }
            }
            AppEffect::BroadcastFrame {
                windows, buffer_id, runtime_gen, shm_name, byte_len, width_px, height_px, seq, dirty_rect,
            } => {
                let mut deliveries = Vec::with_capacity(windows.len());
                for wid in windows {
                    let Some(&conn) = window_to_conn.get(&wid) else { continue };
                    let Some(client) = clients.get_mut(&conn) else { continue };
                    if !client.frames.can_send(buffer_id, runtime_gen, byte_len, dirty_rect.is_some()) {
                        continue;
                    }
                    let waiting = client.frames.missing.get(&buffer_id) == Some(&runtime_gen);
                    let name = if deliveries.is_empty() {
                        shm_name.clone()
                    } else if let Some(copy) = shm_tracker.duplicate_shm(&shm_name, byte_len) {
                        copy
                    } else {
                        client.frames.missing.insert(buffer_id, runtime_gen);
                        let refresh = ServerMsg::RefreshFrame { conn, buffer: buffer_id, generation: runtime_gen };
                        if waiting {
                            let tx = msg_tx.clone();
                            tokio::spawn(async move {
                                tokio::time::sleep(Duration::from_millis(200)).await;
                                let _ = tx.send(refresh);
                            });
                        } else {
                            let _ = msg_tx.send(refresh);
                        }
                        continue;
                    };
                    deliveries.push((conn, name));
                }
                if deliveries.is_empty() {
                    shm_tracker.discard(&shm_name);
                }
                // Consumers can unlink as soon as they receive an event.
                for (conn, name) in deliveries {
                    let client = clients.get_mut(&conn).unwrap();
                    shm_tracker.assign(&name, conn);
                    client.frames.outstanding.insert(name.clone(), (buffer_id, runtime_gen, byte_len));
                    if let Err(err) = client.tx.send(DaemonEvent::FrameReady {
                        buffer_id, runtime_gen, shm_name: name, byte_len, width_px, height_px, seq, dirty_rect,
                    }) {
                        if let DaemonEvent::FrameReady { shm_name, .. } = err.0 {
                            client.frames.outstanding.remove(&shm_name);
                            shm_tracker.discard(&shm_name);
                        }
                    } else if dirty_rect.is_none() {
                        client.frames.missing.remove(&buffer_id);
                        client.frames.deferred.remove(&buffer_id);
                    }
                }
            }
            AppEffect::ClipboardCopy {
                window_id,
                text,
                osc52,
            } => {
                if let Some(ch) = window_to_conn.get(&window_id).and_then(|c| clients.get(c)) {
                    let _ = ch.tx.send(DaemonEvent::ClipboardCopy { text, osc52 });
                }
            }
            AppEffect::SetMouseCapture { window_id, enabled } => {
                if let Some(ch) = window_to_conn.get(&window_id).and_then(|c| clients.get(c)) {
                    let _ = ch.tx.send(DaemonEvent::SetMouseCapture { enabled });
                }
            }
            AppEffect::ReloadEngine => { let _ = msg_tx.send(ServerMsg::ResumeEngine); }
            AppEffect::ReconnectSsh { window_id } => {
                let _ = msg_tx.send(ServerMsg::ReconnectSsh(window_id));
            }
            AppEffect::SaveSession => {
                schedule_debounced_save(save_pending, msg_tx);
            }
            AppEffect::ClientDetached(wid) => {
                if let Some(conn) = window_to_conn.remove(&wid)
                    && let Some(client) = clients.get_mut(&conn)
                {
                    client.window_id = None;
                    let _ = client.tx.send(DaemonEvent::Shutdown {
                        reason: "Terminal detached".to_string(),
                    });
                }
            }
            AppEffect::ShutdownDaemon => {
                should_shutdown = true;
            }
        }
    }

    for wid in rendered_windows {
        push_render_snapshot(app, wid, clients, window_to_conn);
    }

    should_shutdown
}

fn update_ssh_status<E: EngineAdapter>(
    app: &mut BrowserApp<E>,
    clients: &HashMap<u64, ClientHandle>,
    window_to_conn: &HashMap<WindowId, u64>,
    partition: &str,
    disconnected: bool,
    message: &str,
) {
    let mut affected = Vec::new();
    for (&wid, win) in &mut app.windows {
        if win.default_context.partition_name() == partition {
            win.ssh_disconnected = disconnected;
            win.echo_message = Some(message.to_owned());
            affected.push(wid);
        }
    }
    for wid in affected {
        push_render_snapshot(app, wid, clients, window_to_conn);
    }
}

fn push_render_snapshot<E: EngineAdapter>(
    app: &mut BrowserApp<E>,
    wid: WindowId,
    clients: &HashMap<u64, ClientHandle>,
    window_to_conn: &HashMap<WindowId, u64>,
) {
    if let Some(snap) = app.snapshot_for_window(wid)
        && let Some(ch) = window_to_conn.get(&wid).and_then(|c| clients.get(c))
    {
        let _ = ch.tx.send(DaemonEvent::RenderState(snap));
    }
}

fn send_client_error(clients: &HashMap<u64, ClientHandle>, conn_id: u64, message: String) {
    if let Some(ch) = clients.get(&conn_id) {
        let _ = ch.tx.send(DaemonEvent::Error { message });
    }
}

fn schedule_debounced_save(save_pending: &mut bool, msg_tx: &mpsc::UnboundedSender<ServerMsg>) {
    if *save_pending {
        return;
    }
    *save_pending = true;
    let tx = msg_tx.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(500)).await;
        let _ = tx.send(ServerMsg::DebouncedSaveTick);
    });
}

fn acquire_daemon_lock(lock_path: &Path) -> Result<File> {
    let file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(lock_path)
        .with_context(|| format!("failed to open lockfile {}", lock_path.display()))?;
    let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if rc != 0 {
        anyhow::bail!(
            "another sunamid instance is already holding {}",
            lock_path.display()
        );
    }
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::*;
    use sunami_core::engine::MockEngineAdapter;
    use sunami_proto::{BufferId, RuntimeGen};

    #[test]
    fn slow_viewer_resumes_with_one_full_refresh_per_buffer() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut viewer = FrameBudget::default();
        let (id, generation) = (BufferId(7), RuntimeGen(2));
        for i in 0..MAX_VIEWER_FRAMES {
            assert!(viewer.can_send(id, generation, 4, false));
            viewer.outstanding.insert(i.to_string(), (id, generation, 4));
        }
        for _ in 0..100 {
            assert!(!viewer.can_send(id, generation, 4, true));
        }
        viewer.acknowledge("unknown", false, 8, &tx);
        assert!(rx.try_recv().is_err());
        viewer.acknowledge("0", false, 8, &tx);
        assert!(matches!(rx.try_recv(), Ok(ServerMsg::RefreshFrame {
            conn: 8, buffer: BufferId(7), generation: RuntimeGen(2)
        })));
        assert!(rx.try_recv().is_err());
        assert!(!viewer.can_send(id, generation, 4, true));
        assert!(viewer.can_send(id, generation, 4, false));
        assert!(!viewer.can_send(id, generation, MAX_VIEWER_BYTES, false));
        viewer.acknowledge("1", false, 8, &tx);
        viewer.acknowledge("2", true, 8, &tx);
        assert!(viewer.can_send(id, generation, MAX_VIEWER_BYTES + 1, false));
    }

    #[test]
    fn failed_frame_copy_schedules_full_refresh() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = BrowserApp::new(Arc::new(MockEngineAdapter::new()),
            dir.path().into(), dir.path().into(), SqliteStore::open_in_memory().unwrap()).unwrap();
        let mut clients = HashMap::new();
        let mut windows = HashMap::new();
        let mut receivers = Vec::new();
        for id in 1..=2 {
            let wid = WindowId(id);
            let (tx, rx) = mpsc::unbounded_channel();
            receivers.push(rx);
            clients.insert(id, ClientHandle { window_id: Some(wid), tx, frames: FrameBudget::default() });
            windows.insert(wid, id);
        }
        let tracker = ShmTracker::default();
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut send = |name: &str, seq, dirty_rect| {
            tracker.track(name);
            let effect = AppEffect::BroadcastFrame {
                windows: vec![WindowId(1), WindowId(2)], buffer_id: BufferId(1),
                runtime_gen: RuntimeGen(1), shm_name: name.into(), byte_len: 4,
                width_px: 1, height_px: 1, seq, dirty_rect,
            };
            dispatch_effects(vec![effect], &mut app, &mut clients, &mut windows,
                &tracker, &mut false, &tx);
        };
        let missing = format!("/sn_missing_{}", std::process::id());
        send(&missing, 1, None);
        assert!(matches!(rx.try_recv(), Ok(ServerMsg::RefreshFrame { conn: 2, .. })));
        assert!(receivers[0].try_recv().is_ok());
        assert!(receivers[1].try_recv().is_err());
        let patch = Some(sunami_proto::PixelRect { x: 0, y: 0, width: 1, height: 1 });
        send(&missing, 2, patch);
        assert!(receivers[0].try_recv().is_ok());
        assert!(receivers[1].try_recv().is_err(), "patch before recovery");

        for (seq, dirty) in [(3, None), (4, patch)] {
            let original = format!("/sn_test_{}_{}", std::process::id(), seq);
            let pixel = seq as u32;
            let name = std::ffi::CString::new(original.as_str()).unwrap();
            unsafe {
                let fd = libc::shm_open(name.as_ptr(), libc::O_CREAT | libc::O_EXCL | libc::O_RDWR, 0o600u32);
                assert!(fd >= 0);
                assert_eq!(libc::ftruncate(fd, 4), 0);
                let ptr = libc::mmap(std::ptr::null_mut(), 4, libc::PROT_WRITE, libc::MAP_SHARED, fd, 0);
                assert_ne!(ptr, libc::MAP_FAILED);
                ptr.cast::<u32>().write(pixel);
                libc::munmap(ptr, 4);
                libc::close(fd);
            }
            send(&original, seq, dirty);
            for (i, receiver) in receivers.iter_mut().enumerate() {
                let DaemonEvent::FrameReady { shm_name, seq: received, dirty_rect, .. } =
                    receiver.try_recv().unwrap() else { panic!("expected frame") };
                assert_eq!((received, dirty_rect), (seq, dirty));
                assert_eq!(original == shm_name, i == 0);
                let cname = std::ffi::CString::new(shm_name.as_str()).unwrap();
                unsafe {
                    if seq == 4 && i == 1 {
                        tracker.ack(&shm_name, 1); // Another viewer cannot release ownership.
                        tracker.disconnect(2);
                        assert!(libc::shm_open(cname.as_ptr(), libc::O_RDONLY, 0) < 0);
                        continue;
                    }
                    let fd = libc::shm_open(cname.as_ptr(), libc::O_RDONLY, 0);
                    assert!(fd >= 0);
                    assert_eq!(libc::shm_unlink(cname.as_ptr()), 0);
                    let ptr = libc::mmap(std::ptr::null_mut(), 4, libc::PROT_READ, libc::MAP_SHARED, fd, 0);
                    assert_ne!(ptr, libc::MAP_FAILED);
                    assert_eq!(ptr.cast::<u32>().read(), pixel);
                    libc::munmap(ptr, 4);
                    libc::close(fd);
                }
                tracker.ack(&shm_name, i as u64 + 1);
            }
        }
    }
}
