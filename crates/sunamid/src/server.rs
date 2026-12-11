use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use chrono::Utc;
use sunami_core::app::{AppEffect, BrowserApp};
use sunami_core::engine::EngineAdapter;
use sunami_core::storage::SqliteStore;
use sunami_proto::{
    ClientRequest, DaemonEvent, PROTOCOL_VERSION, WindowId, read_frame, write_frame,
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
    ReconnectSsh(WindowId),
    IdleSweepTick,
    DebouncedSaveTick,
    ReapShmTick,
    SignalShutdown,
}

struct ClientHandle {
    window_id: Option<WindowId>,
    tx: mpsc::UnboundedSender<DaemonEvent>,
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

    let eng_fwd_tx = msg_tx.clone();
    tokio::spawn(async move {
        while let Some(ev) = engine_rx.recv().await {
            if eng_fwd_tx.send(ServerMsg::Supervisor(ev)).is_err() {
                break;
            }
        }
    });

    let timer_tx = msg_tx.clone();
    tokio::spawn(async move {
        let mut idle_tick = tokio::time::interval(Duration::from_secs(60));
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

    while let Some(msg) = msg_rx.recv().await {
        match msg {
            ServerMsg::ClientConnected { conn_id, tx } => {
                clients.insert(
                    conn_id,
                    ClientHandle {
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
                                    send_client_error(&clients, conn_id, format!("{err}"));
                                    continue;
                                }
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
                        Err(err) => send_client_error(&clients, conn_id, format!("{err}")),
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
                        && let Some(w) = app.windows.get_mut(&wid)
                    {
                        w.focused = focused;
                    }
                }
                ClientRequest::OpenUrls {
                    urls,
                    context,
                    background,
                } => match app.open_urls(urls, context, background).await {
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
                            buffers: app.buffers.len(),
                            live_runtimes,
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
                ClientRequest::AckFrame { shm_name, .. } => {
                    shm_tracker.ack(&shm_name);
                }
            },
            ServerMsg::ClientDisconnected { conn_id } => {
                if let Some(ch) = clients.remove(&conn_id)
                    && let Some(wid) = ch.window_id
                {
                    window_to_conn.remove(&wid);
                    let _ = app.detach_window(wid).await;
                }
            }
            ServerMsg::Supervisor(SupervisorEvent::Engine(evt)) => {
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
                if let Some(el) = &restart_electron
                    && worker_restart_attempts < 3
                {
                    worker_restart_attempts += 1;
                    let delay_ms = 200u64 * 3u64.pow(worker_restart_attempts - 1);
                    tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                    if el.start_worker().await.is_ok() {
                        worker_restart_attempts = 0;
                        if let Ok(reload_eff) = app.reload_visible_suspended_buffers().await {
                            dispatch_effects(
                                reload_eff,
                                &mut app,
                                &mut clients,
                                &mut window_to_conn,
                                &shm_tracker,
                                &mut save_pending,
                                &msg_tx,
                            );
                        }
                    }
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
                    let _ = app.save_session_now();
                }
            }
            ServerMsg::ReapShmTick => {
                for partition in ssh_mgr.reap_exited() {
                    update_ssh_status(&mut app, &clients, &window_to_conn, &partition, true, "SSH tunnel disconnected");
                }
                let _ = shm_tracker.reap_expired(Duration::from_secs(4));
            }
            ServerMsg::SignalShutdown => break,
        }
    }

    let _ = app.save_session_now();
    ssh_mgr.shutdown_all().await;
    if let Some(el) = restart_electron {
        el.shutdown().await;
    }
    for ch in clients.values() {
        let _ = ch.tx.send(DaemonEvent::Shutdown {
            reason: "sunamid shutting down".to_string(),
        });
    }
    if paths.socket_path.exists() {
        let _ = fs::remove_file(&paths.socket_path);
    }
    Ok(())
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

fn dispatch_effects<E: EngineAdapter>(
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
    let mut frame_primary_used = false;

    for eff in effects {
        match eff {
            AppEffect::RenderWindow(wid) => {
                if !rendered_windows.contains(&wid) {
                    rendered_windows.push(wid);
                }
            }
            AppEffect::BroadcastFrame {
                window_id,
                buffer_id,
                runtime_gen,
                shm_name,
                byte_len,
                width_px,
                height_px,
                seq,
                dirty_rect,
            } => {
                if let Some(ch) = window_to_conn.get(&window_id).and_then(|c| clients.get(c)) {
                    let target_shm = if !frame_primary_used {
                        frame_primary_used = true;
                        Some(shm_name)
                    } else {
                        shm_tracker.duplicate_shm(&shm_name, byte_len)
                    };
                    if let Some(final_shm) = target_shm {
                        let _ = ch.tx.send(DaemonEvent::FrameReady {
                            buffer_id,
                            runtime_gen,
                            shm_name: final_shm,
                            byte_len,
                            width_px,
                            height_px,
                            seq,
                            dirty_rect,
                        });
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
