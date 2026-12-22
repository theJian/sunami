use std::fs::OpenOptions;
use std::io::Write;
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::Result;
use clap::{Parser, Subcommand};
use sunami::daemon_client::{DaemonRpcConn, DaemonRpcWriter, default_socket_path};
use sunami::input_parser::{InputParser, ParsedTerminalInput};
use sunami::kitty_gfx::{encode_osc52_copy, unlink_shm_best_effort};
use sunami::renderer::TuiRenderer;
use sunami::terminal::{
    GraphicsTransport, TerminalGuard, TerminalMetrics, contradicts_cell, spawn_signal_watcher,
};
use sunami_proto::{BufferId, ClientRequest, DaemonEvent, MouseEventKind, StorageContext};
use tokio::sync::mpsc;

#[derive(Debug, Parser)]
#[command(name = "sunami", about = "Keyboard-driven terminal web browser")]
struct Cli {
    #[arg(long, help = "Named persistent profile (default: 'default')")]
    profile: Option<String>,
    #[arg(long, help = "Start in an ephemeral Private Context")]
    private: bool,
    #[arg(long, value_name = "HOST", help = "Route session through managed SSH SOCKS5 tunnel")]
    ssh: Option<String>,
    #[arg(long, help = "Disable GPU IOSurface OSR and use NativeImage CPU fallback")]
    disable_gpu_osr: bool,
    #[arg(long, help = "Custom sunamid Unix socket path")]
    socket: Option<PathBuf>,
    #[arg(value_name = "URL", help = "Initial URL(s) to open")]
    urls: Vec<String>,
    #[command(subcommand)]
    subcommand: Option<Commands>,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Open URL(s) in the running daemon.
    Open {
        #[arg(long)]
        profile: Option<String>,
        #[arg(long)]
        private: bool,
        #[arg(long)]
        background: bool,
        urls: Vec<String>,
    },
    /// Execute a named Sunami command against sunamid.
    Cmd {
        #[arg(long)]
        buffer: Option<u64>,
        command: String,
        args: Vec<String>,
    },
    /// List buffers in the running daemon.
    Buffers,
    /// Inspect or control the sunamid daemon.
    Daemon {
        #[command(subcommand)]
        action: DaemonAction,
    },
}

#[derive(Debug, Subcommand)]
enum DaemonAction {
    Status,
    Stop,
    Restart,
}

fn env_dpr() -> f64 {
    std::env::var("SUNAMI_DPR")
        .ok()
        .and_then(|v| v.trim().parse::<f64>().ok())
        .filter(|v| v.is_finite() && *v > 0.0)
        .unwrap_or(0.0)
}

fn render_debug_enabled() -> bool {
    std::env::var("SUNAMI_RENDER_DEBUG")
        .is_ok_and(|v| matches!(v.trim(), "1" | "true" | "yes"))
}

fn render_debug(msg: &str) {
    if !render_debug_enabled() {
        return;
    }
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    let log_dir = home.join("Library/Logs/sunami");
    if std::fs::create_dir_all(&log_dir).is_ok()
        && let Ok(mut f) = OpenOptions::new()
            .create(true)
            .append(true)
            .open(log_dir.join("render.log"))
    {
        let ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_millis());
        let _ = writeln!(f, "[{ms}] {msg}");
    }
}

fn resolve_context(
    profile: Option<String>,
    private: bool,
    ssh_host: Option<&str>,
) -> StorageContext {
    if private {
        StorageContext::Private {
            id: uuid::Uuid::new_v4().to_string(),
        }
    } else if let Some(host) = ssh_host {
        StorageContext::Ssh {
            host: host.to_string(),
            session_id: uuid::Uuid::new_v4().to_string(),
        }
    } else {
        StorageContext::Profile {
            name: profile.unwrap_or_else(|| "default".to_string()),
        }
    }
}

#[test]
fn ephemeral_contexts_are_unique_even_with_the_same_process_and_host() {
    for (private, host) in [(true, None), (false, Some("example"))] {
        let first = resolve_context(None, private, host);
        let second = resolve_context(None, private, host);
        assert_ne!(first.partition_name(), second.partition_name());
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    let socket_path = cli.socket.clone().unwrap_or_else(default_socket_path);

    if let Some(sub) = cli.subcommand {
        return handle_subcommand(sub, &socket_path, cli.disable_gpu_osr).await;
    }

    let context = resolve_context(cli.profile, cli.private, cli.ssh.as_deref());
    run_interactive_tui(
        &socket_path,
        cli.urls,
        context,
        cli.ssh,
        cli.disable_gpu_osr,
    )
    .await
}

async fn handle_subcommand(
    sub: Commands,
    socket_path: &PathBuf,
    disable_gpu_osr: bool,
) -> Result<()> {
    match sub {
        Commands::Open {
            profile,
            private,
            background,
            urls,
        } => {
            let mut conn =
                DaemonRpcConn::connect_or_autostart(socket_path, disable_gpu_osr).await?;
            let context = resolve_context(profile, private, None);
            conn.send(&ClientRequest::OpenUrls {
                urls,
                context,
                background,
            })
            .await?;
            if let Some(reply) = conn.recv().await? {
                println!("{}", serde_json::to_string_pretty(&reply)?);
            }
        }
        Commands::Cmd {
            buffer,
            command,
            args,
        } => {
            let mut conn = DaemonRpcConn::connect_existing(socket_path).await?;
            conn.send(&ClientRequest::RunCommand {
                command,
                args,
                buffer_id: buffer.map(BufferId),
            })
            .await?;
            if let Some(reply) = conn.recv().await? {
                println!("{}", serde_json::to_string_pretty(&reply)?);
                if matches!(
                    reply,
                    DaemonEvent::CommandResult { ok: false, .. } | DaemonEvent::Error { .. }
                ) {
                    std::process::exit(1);
                }
            }
        }
        Commands::Buffers => {
            let mut conn = DaemonRpcConn::connect_existing(socket_path).await?;
            conn.send(&ClientRequest::ListBuffers).await?;
            if let Some(reply) = conn.recv().await? {
                println!("{}", serde_json::to_string_pretty(&reply)?);
                if matches!(reply, DaemonEvent::Error { .. }) {
                    std::process::exit(1);
                }
            }
        }
        Commands::Daemon { action } => match action {
            DaemonAction::Status => {
                let mut conn = DaemonRpcConn::connect_existing(socket_path).await?;
                conn.send(&ClientRequest::DaemonStatus).await?;
                if let Some(reply) = conn.recv().await? {
                    println!("{}", serde_json::to_string_pretty(&reply)?);
                }
            }
            DaemonAction::Stop => {
                if let Some(reply) = DaemonRpcConn::stop_daemon(socket_path).await? {
                    println!("{}", serde_json::to_string_pretty(&reply)?);
                }
            }
            DaemonAction::Restart => {
                let _ = DaemonRpcConn::stop_daemon(socket_path).await;
                let _ =
                    DaemonRpcConn::connect_or_autostart(socket_path, disable_gpu_osr).await?;
                println!("sunamid restarted");
            }
        },
    }
    Ok(())
}

async fn wait_for_deadline(deadline: Option<tokio::time::Instant>) {
    match deadline {
        Some(at) => tokio::time::sleep_until(at).await,
        None => std::future::pending().await,
    }
}

async fn run_interactive_tui(
    socket_path: &PathBuf,
    initial_urls: Vec<String>,
    context: StorageContext,
    ssh_host: Option<String>,
    disable_gpu_osr: bool,
) -> Result<()> {
    let mut conn = DaemonRpcConn::connect_or_autostart(socket_path, disable_gpu_osr).await?;

    let (guard, mut metrics, caps, initial_pending) = TerminalGuard::enter()?;
    render_debug(&format!(
        "startup metrics={metrics:?} caps={caps:?} initial_pending_bytes={}",
        initial_pending.len()
    ));

    let (resize_tx, mut resize_rx) = mpsc::unbounded_channel::<()>();
    let (sig_quit_tx, mut sig_quit_rx) = mpsc::unbounded_channel::<()>();
    spawn_signal_watcher(resize_tx, sig_quit_tx)?;

    let supports_patches = caps.identity.takes_patches()
        && caps.transport != GraphicsTransport::Inline
        && !caps.wrapper.relayed();

    conn.send(&ClientRequest::AttachWindow {
        cols: metrics.cols,
        rows: metrics.rows,
        cell_w: metrics.cell_w,
        cell_h: metrics.cell_h,
        dpr: env_dpr(),
        initial_urls,
        context,
        ssh_host,
        supports_patches,
    })
    .await?;

    let (mut rpc_reader, mut rpc_writer) = conn.into_split();
    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel::<Result<Option<DaemonEvent>>>();
    tokio::spawn(async move {
        loop {
            let item = rpc_reader.recv().await;
            let stop = matches!(item, Ok(None) | Err(_));
            if ev_tx.send(item).is_err() || stop {
                break;
            }
        }
    });

    // Dedicated polling TTY input thread using a self-pipe so exit never deadlocks
    // XNU close(/dev/tty) against a concurrent blocking read(/dev/tty).
    let (tty_reader, mut tty_rx) = spawn_tty_reader(guard.read_fd())?;

    let mut parser =
        InputParser::with_capabilities(caps.mouse_pixels, (metrics.cell_w, metrics.cell_h));
    let mut renderer = TuiRenderer::with_cell_size(caps, (metrics.cell_w, metrics.cell_h));
    let mut background_host = None;
    let mut esc_deadline: Option<tokio::time::Instant> = None;

    if !initial_pending.is_empty() {
        for parsed in parser.feed(&initial_pending) {
            handle_parsed_input(
                &mut rpc_writer,
                &mut metrics,
                &mut parser,
                &mut renderer,
                parsed,
            )
            .await?;
        }
        if parser.has_pending_escape() {
            esc_deadline = Some(tokio::time::Instant::now() + Duration::from_millis(25));
        }
    }

    loop {
        tokio::select! {
            biased;
            _ = sig_quit_rx.recv() => {
                let _ = rpc_writer.send(&ClientRequest::DetachWindow).await;
                break;
            }
            _ = resize_rx.recv() => {
                if let Ok(m) = guard.metrics()
                    && m != metrics
                {
                    metrics = m;
                    parser.set_cell_size(m.cell_w, m.cell_h);
                    renderer.set_cell_size(m.cell_w, m.cell_h);
                    render_debug(&format!("sigwinch resize metrics={m:?}"));
                    let _ = rpc_writer.send(&ClientRequest::ResizeWindow {
                        cols: m.cols,
                        rows: m.rows,
                        cell_w: m.cell_w,
                        cell_h: m.cell_h,
                        dpr: env_dpr(),
                    }).await;
                }
            }
            maybe_bytes = tty_rx.recv() => {
                let Some(mut bytes) = maybe_bytes else {
                    break;
                };
                loop {
                    let mut events = parser.feed(&bytes);
                    if let Some(dark) = parser.take_background_dark()
                        && let Some(host) = background_host.take()
                    {
                        rpc_writer.send(&ClientRequest::TerminalBackground { host, dark }).await?;
                    }
                    if events.len() > 1
                        && let Some(snapshot) = renderer.last_snapshot()
                        && snapshot.prompt.is_none()
                        && let [pane] = snapshot.panes.as_slice()
                    {
                        coalesce_hover(&mut events, pane.full_pixel_rect.width, pane.crop_height_px);
                    }
                    for parsed in events {
                        handle_parsed_input(&mut rpc_writer, &mut metrics, &mut parser, &mut renderer, parsed).await?;
                    }
                    let Ok(next) = tty_rx.try_recv() else { break };
                    bytes = next;
                }
                esc_deadline = if parser.has_pending_escape() {
                    Some(tokio::time::Instant::now() + Duration::from_millis(25))
                } else {
                    None
                };
            }
            _ = wait_for_deadline(esc_deadline) => {
                esc_deadline = None;
                if let Some(parsed) = parser.flush_pending_escape() {
                    handle_parsed_input(&mut rpc_writer, &mut metrics, &mut parser, &mut renderer, parsed).await?;
                }
            }
            _ = wait_for_deadline(renderer.progress_deadline()) => {
                if let Some(seq) = renderer.render_progress(tokio::time::Instant::now()) {
                    guard.write_frame(seq.as_bytes())?;
                }
            }
            maybe_ev_res = ev_rx.recv() => {
                let Some(first) = maybe_ev_res else {
                    break;
                };
                let mut batch: Vec<DaemonEvent> = Vec::new();
                let mut terminal_err: Option<anyhow::Error> = None;
                let mut eof = false;
                match first {
                    Ok(Some(ev)) => batch.push(ev),
                    Ok(None) => eof = true,
                    Err(e) => terminal_err = Some(e),
                }
                if !eof && terminal_err.is_none() {
                    while let Ok(next) = ev_rx.try_recv() {
                        match next {
                            Ok(Some(ev)) => batch.push(ev),
                            Ok(None) => {
                                eof = true;
                                break;
                            }
                            Err(e) => {
                                terminal_err = Some(e);
                                break;
                            }
                        }
                    }
                }

                let mut frame_run: Vec<DaemonEvent> = Vec::new();
                let mut should_break = false;
                for ev in batch {
                    if matches!(ev, DaemonEvent::FrameReady { .. }) {
                        frame_run.push(ev);
                        continue;
                    }
                    // The pointer is independent of page pixels. Keep queued frames
                    // together so a newer full frame can still supersede an older one.
                    if let DaemonEvent::SetPointerShape { cursor } = ev {
                        guard.set_pointer_shape(&cursor)?;
                        continue;
                    }
                    flush_frame_run(&mut frame_run, &mut renderer, &guard, &mut rpc_writer).await?;
                    match ev {
                        DaemonEvent::WindowAttached { snapshot, .. } | DaemonEvent::RenderState(snapshot) => {
                            if renderer.last_snapshot().is_none() {
                                guard.set_mouse_capture(snapshot.status_bar.mouse_enabled)?;
                            }
                            let seq = renderer.render(&snapshot);
                            guard.write_frame(seq.as_bytes())?;
                            ack_consumed_frames(&mut rpc_writer, &mut renderer).await?;
                        }
                        DaemonEvent::ClipboardCopy { text, osc52 } => {
                            if osc52 {
                                let seq = encode_osc52_copy(&text, caps.wrapper);
                                guard.write_frame(seq.as_bytes())?;
                            }
                        }
                        DaemonEvent::QueryBackground { host } => {
                            background_host = Some(host);
                            guard.write_frame(parser.query_background())?;
                        }
                        DaemonEvent::SetMouseCapture { enabled } => {
                            guard.set_mouse_capture(enabled)?;
                        }
                        DaemonEvent::Shutdown { .. } => {
                            should_break = true;
                            break;
                        }
                        DaemonEvent::Error { message } => {
                            if renderer.last_snapshot().is_none() {
                                anyhow::bail!("could not attach terminal: {message}");
                            }
                            if let Some(mut snapshot) = renderer.last_snapshot().cloned() {
                                snapshot.status_bar.echo_message = Some(message);
                                guard.write_frame(renderer.render(&snapshot).as_bytes())?;
                            }
                        }
                        _ => {}
                    }
                }
                flush_frame_run(&mut frame_run, &mut renderer, &guard, &mut rpc_writer).await?;

                if should_break || eof {
                    break;
                }
                if let Some(err) = terminal_err {
                    return Err(err);
                }
            }
        }
    }

    drop(tty_reader);
    drop(guard);
    Ok(())
}

/// Stops the `/dev/tty` reader thread via its self-pipe before `TerminalGuard` closes `/dev/tty`.
struct TtyReaderGuard {
    wake_write_fd: libc::c_int,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl Drop for TtyReaderGuard {
    fn drop(&mut self) {
        if self.wake_write_fd >= 0 {
            let byte: u8 = 1;
            let _ = unsafe {
                libc::write(
                    self.wake_write_fd,
                    (&byte as *const u8).cast::<libc::c_void>(),
                    1,
                )
            };
            unsafe {
                libc::close(self.wake_write_fd);
            }
            self.wake_write_fd = -1;
        }
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn spawn_tty_reader(
    tty_read_fd: libc::c_int,
) -> Result<(TtyReaderGuard, mpsc::UnboundedReceiver<Vec<u8>>)> {
    let mut fds = [-1 as libc::c_int; 2];
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    let wake_r = fds[0];
    let wake_w = fds[1];
    for fd in [wake_r, wake_w] {
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
        if flags >= 0 {
            let _ = unsafe { libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC) };
        }
    }

    let (tty_tx, tty_rx) = mpsc::unbounded_channel::<Vec<u8>>();
    let handle = match std::thread::Builder::new()
        .name("sunami-tty-reader".to_string())
        .spawn(move || {
            let mut buf = [0u8; 4096];
            loop {
                let Ok((tty_ready, wake_ready)) = select_read_two(tty_read_fd, wake_r) else {
                    break;
                };
                if wake_ready {
                    break;
                }
                if tty_ready {
                    let n = unsafe {
                        libc::read(
                            tty_read_fd,
                            buf.as_mut_ptr().cast::<libc::c_void>(),
                            buf.len(),
                        )
                    };
                    if n < 0 {
                        let err = std::io::Error::last_os_error();
                        if err.kind() == std::io::ErrorKind::Interrupted {
                            continue;
                        }
                        break;
                    }
                    if n == 0 || tty_tx.send(buf[..n as usize].to_vec()).is_err() {
                        break;
                    }
                }
            }
            unsafe {
                libc::close(wake_r);
            }
        }) {
        Ok(h) => h,
        Err(err) => {
            unsafe {
                libc::close(wake_r);
                libc::close(wake_w);
            }
            return Err(err.into());
        }
    };

    Ok((
        TtyReaderGuard {
            wake_write_fd: wake_w,
            handle: Some(handle),
        },
        tty_rx,
    ))
}

fn select_read_two(fd_a: libc::c_int, fd_b: libc::c_int) -> std::io::Result<(bool, bool)> {
    if fd_a < 0 || fd_b < 0 || (fd_a.max(fd_b) as usize) >= libc::FD_SETSIZE {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "file descriptor out of FD_SETSIZE range for select",
        ));
    }
    loop {
        let mut rfds: libc::fd_set = unsafe { std::mem::zeroed() };
        unsafe {
            libc::FD_ZERO(&mut rfds);
            libc::FD_SET(fd_a, &mut rfds);
            libc::FD_SET(fd_b, &mut rfds);
        }
        let nfds = fd_a.max(fd_b) + 1;
        let rc = unsafe {
            libc::select(
                nfds,
                &mut rfds,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        if rc < 0 {
            let err = std::io::Error::last_os_error();
            if err.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err);
        }
        let ready_a = unsafe { libc::FD_ISSET(fd_a, &rfds) };
        let ready_b = unsafe { libc::FD_ISSET(fd_b, &rfds) };
        return Ok((ready_a, ready_b));
    }
}

async fn flush_frame_run(
    run: &mut Vec<DaemonEvent>,
    renderer: &mut TuiRenderer,
    guard: &TerminalGuard,
    rpc_writer: &mut DaemonRpcWriter,
) -> Result<()> {
    if run.is_empty() {
        return Ok(());
    }
    let mut last_full_idx: std::collections::HashMap<BufferId, usize> =
        std::collections::HashMap::new();
    for (i, ev) in run.iter().enumerate() {
        if let DaemonEvent::FrameReady {
            buffer_id,
            dirty_rect: None,
            ..
        } = ev
        {
            last_full_idx.insert(*buffer_id, i);
        }
    }

    let mut out = String::with_capacity(2048);
    out.push_str("\x1b[?2026h");
    let body_start = out.len();
    let mut extra_acks: Vec<(BufferId, u64, String)> = Vec::new();
    let mut rendered_full_bufs: std::collections::HashSet<BufferId> =
        std::collections::HashSet::new();

    for (i, ev) in run.drain(..).enumerate() {
        let DaemonEvent::FrameReady {
            buffer_id,
            shm_name,
            byte_len,
            width_px,
            height_px,
            seq,
            dirty_rect,
            ..
        } = ev
        else {
            continue;
        };

        if let Some(&cutoff) = last_full_idx.get(&buffer_id)
            && i < cutoff
        {
            unlink_shm_best_effort(&shm_name);
            extra_acks.push((buffer_id, seq, shm_name));
            continue;
        }

        match dirty_rect {
            None => {
                renderer.on_frame_ready(
                    buffer_id,
                    shm_name,
                    byte_len,
                    width_px,
                    height_px,
                    seq,
                );
                if !rendered_full_bufs.contains(&buffer_id)
                    && renderer.render_full_frame_into(buffer_id, &mut out)
                {
                    rendered_full_bufs.insert(buffer_id);
                    render_debug(&format!(
                        "frame_update buffer={} size={}x{} seq={seq} dirty=full",
                        buffer_id.0, width_px, height_px
                    ));
                }
            }
            Some(rect) => {
                let patched = renderer.render_patch_into(
                    buffer_id,
                    shm_name,
                    byte_len,
                    width_px,
                    height_px,
                    rect,
                    seq,
                    &mut out,
                );
                render_debug(&format!(
                    "frame_patch buffer={} size={}x{} seq={seq} dirty_rect={},{} {}x{} applied={patched}",
                    buffer_id.0, width_px, height_px, rect.x, rect.y, rect.width, rect.height
                ));
            }
        }
    }

    if out.len() > body_start {
        out.push_str("\x1b[?2026l");
        guard.write_frame(out.as_bytes())?;
    }

    for (buffer_id, seq, shm_name) in extra_acks {
        let _ = rpc_writer
            .send(&ClientRequest::AckFrame {
                buffer_id,
                seq,
                shm_name,
            })
            .await;
    }
    ack_consumed_frames(rpc_writer, renderer).await?;
    Ok(())
}

async fn ack_consumed_frames(
    rpc_writer: &mut DaemonRpcWriter,
    renderer: &mut TuiRenderer,
) -> Result<()> {
    for (buffer_id, seq, shm_name) in renderer.take_acked_frames() {
        let _ = rpc_writer
            .send(&ClientRequest::AckFrame {
                buffer_id,
                seq,
                shm_name,
            })
            .await;
    }
    for buffer_id in renderer.take_refresh_requests() {
        rpc_writer.send(&ClientRequest::RefreshFrame { buffer_id }).await?;
    }
    Ok(())
}

// Only collapse a single read of plain motion inside one pane. Mixed reads
// (including modifier changes, dragging, or crossing the status bar) stay intact.
fn coalesce_hover(events: &mut Vec<ParsedTerminalInput>, width: u32, height: u32) {
    use ParsedTerminalInput::Mouse;
    if let Some(Mouse(last)) = events.last()
        && events.iter().all(|event| matches!(event, Mouse(m)
            if m.kind == MouseEventKind::Move && m.modifiers == last.modifiers
            && m.x_px < width && m.y_px < height))
    {
        let latest = *last;
        events.clear();
        events.push(Mouse(latest));
    }
}

async fn handle_parsed_input(
    rpc_writer: &mut DaemonRpcWriter,
    metrics: &mut TerminalMetrics,
    parser: &mut InputParser,
    renderer: &mut TuiRenderer,
    parsed: ParsedTerminalInput,
) -> Result<()> {
    match parsed {
        ParsedTerminalInput::Key(k) => rpc_writer.send(&ClientRequest::KeyInput(k)).await,
        ParsedTerminalInput::Text(text) | ParsedTerminalInput::Paste(text) => {
            rpc_writer.send(&ClientRequest::TextInput { text }).await
        }
        ParsedTerminalInput::Mouse(m) => rpc_writer.send(&ClientRequest::MouseInput(m)).await,
        ParsedTerminalInput::Focus(focused) => {
            rpc_writer.send(&ClientRequest::FocusChanged { focused }).await
        }
        ParsedTerminalInput::Resize {
            cols,
            rows,
            width_px,
            height_px,
        } => {
            let ws_cell = if width_px > 0 && height_px > 0 {
                Some(((width_px / cols.max(1)).max(1), (height_px / rows.max(1)).max(1)))
            } else {
                None
            };
            let (cell_w, cell_h) = match ws_cell {
                Some(wc) if contradicts_cell(Some(wc), (metrics.cell_w, metrics.cell_h)) => wc,
                Some(wc) if metrics.cell_w == 0 || metrics.cell_h == 0 => wc,
                _ => (metrics.cell_w, metrics.cell_h),
            };
            let next = TerminalMetrics {
                cols,
                rows,
                xpixel: if width_px > 0 {
                    width_px
                } else {
                    cols.saturating_mul(cell_w)
                },
                ypixel: if height_px > 0 {
                    height_px
                } else {
                    rows.saturating_mul(cell_h)
                },
                cell_w,
                cell_h,
            };
            if next != *metrics {
                *metrics = next;
                parser.set_cell_size(cell_w, cell_h);
                renderer.set_cell_size(cell_w, cell_h);
                render_debug(&format!("in-band resize metrics={next:?}"));
                rpc_writer
                    .send(&ClientRequest::ResizeWindow {
                        cols: next.cols,
                        rows: next.rows,
                        cell_w: next.cell_w,
                        cell_h: next.cell_h,
                        dpr: env_dpr(),
                    })
                    .await?;
            }
            Ok(())
        }
        ParsedTerminalInput::CellSize { cell_w, cell_h } => {
            let existing_ws = (metrics.cell_w, metrics.cell_h);
            if !contradicts_cell(Some(existing_ws), (cell_w, cell_h))
                && (cell_w, cell_h) != (metrics.cell_w, metrics.cell_h)
            {
                metrics.cell_w = cell_w;
                metrics.cell_h = cell_h;
                metrics.xpixel = metrics.cols.saturating_mul(cell_w);
                metrics.ypixel = metrics.rows.saturating_mul(cell_h);
                parser.set_cell_size(cell_w, cell_h);
                renderer.set_cell_size(cell_w, cell_h);
                render_debug(&format!("cell_size report metrics={metrics:?}"));
                rpc_writer
                    .send(&ClientRequest::ResizeWindow {
                        cols: metrics.cols,
                        rows: metrics.rows,
                        cell_w: metrics.cell_w,
                        cell_h: metrics.cell_h,
                        dpr: env_dpr(),
                    })
                    .await?;
            }
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hover_burst_keeps_the_last_position_and_preserves_mixed_reads() {
        let first = "\x1b[<35;1;2M";
        let last = "\x1b[<35;5;6M";
        let mut events = InputParser::new().feed(format!("{first}{last}").as_bytes());
        coalesce_hover(&mut events, 800, 480);
        assert_eq!(events, InputParser::new().feed(last.as_bytes()));

        for barrier in [
            "\x1b[<51;2;3M", "\x1b[<0;2;3M", "\x1b[<0;2;3m", "\x1b[<32;2;3M",
            "\x1b[<65;2;3M", "\x1b[<35;2;481M", "\x1b[O", "\x1b[6;20;10t", "k",
        ] {
            let bytes = format!("{first}{barrier}{last}");
            let mut events = InputParser::new().feed(bytes.as_bytes());
            let original = events.clone();
            coalesce_hover(&mut events, 800, 480);
            assert_eq!(events, original, "barrier {barrier:?}");
        }
    }
}
