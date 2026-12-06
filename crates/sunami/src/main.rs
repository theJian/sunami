use std::os::fd::AsRawFd;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::Result;
use clap::{Parser, Subcommand};
use sunami::daemon_client::{DaemonRpcConn, default_socket_path};
use sunami::input_parser::{InputParser, ParsedTerminalInput};
use sunami::kitty_gfx::encode_osc52_copy;
use sunami::renderer::TuiRenderer;
use sunami::terminal::{TerminalGuard, spawn_signal_watcher};
use sunami_proto::{BufferId, ClientRequest, DaemonEvent, StorageContext};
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

fn resolve_context(profile: Option<String>, private: bool, ssh_host: Option<&str>) -> StorageContext {
    if private {
        StorageContext::Private {
            id: format!("p_{}", std::process::id()),
        }
    } else if let Some(host) = ssh_host {
        StorageContext::Ssh {
            host: host.to_string(),
            session_id: format!("s_{}", std::process::id()),
        }
    } else {
        StorageContext::Profile {
            name: profile.unwrap_or_else(|| "default".to_string()),
        }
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
            let mut conn = DaemonRpcConn::connect_or_autostart(socket_path, disable_gpu_osr).await?;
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
                if matches!(reply, DaemonEvent::CommandResult { ok: false, .. }) {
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
                let mut conn = DaemonRpcConn::connect_existing(socket_path).await?;
                conn.send(&ClientRequest::DaemonStop).await?;
                if let Some(reply) = conn.recv().await? {
                    println!("{}", serde_json::to_string_pretty(&reply)?);
                }
            }
            DaemonAction::Restart => {
                if let Ok(mut conn) = DaemonRpcConn::connect_existing(socket_path).await {
                    let _ = conn.send(&ClientRequest::DaemonStop).await;
                    let _ = conn.recv().await;
                    tokio::time::sleep(Duration::from_millis(200)).await;
                }
                let _ = DaemonRpcConn::connect_or_autostart(socket_path, disable_gpu_osr).await?;
                println!("sunamid restarted");
            }
        },
    }
    Ok(())
}

async fn run_interactive_tui(
    socket_path: &PathBuf,
    initial_urls: Vec<String>,
    context: StorageContext,
    ssh_host: Option<String>,
    disable_gpu_osr: bool,
) -> Result<()> {
    let mut conn = DaemonRpcConn::connect_or_autostart(socket_path, disable_gpu_osr).await?;

    let tty_fd = std::io::stdin().as_raw_fd();
    let (guard, metrics) = TerminalGuard::enter(tty_fd, false)?;

    let (resize_tx, mut resize_rx) = mpsc::unbounded_channel::<()>();
    let (sig_quit_tx, mut sig_quit_rx) = mpsc::unbounded_channel::<()>();
    spawn_signal_watcher(resize_tx, sig_quit_tx)?;

    conn.send(&ClientRequest::AttachWindow {
        cols: metrics.cols,
        rows: metrics.rows,
        cell_w: metrics.cell_w,
        cell_h: metrics.cell_h,
        dpr: 2.0,
        initial_urls,
        context,
        ssh_host,
    })
    .await?;

    // Dedicated blocking TTY input thread so kqueue/PTY quirks never stall keyboard events.
    let (tty_tx, mut tty_rx) = mpsc::unbounded_channel::<Vec<u8>>();
    std::thread::spawn(move || {
        let mut buf = [0u8; 4096];
        loop {
            let n = unsafe {
                libc::read(
                    tty_fd,
                    buf.as_mut_ptr().cast::<libc::c_void>(),
                    buf.len(),
                )
            };
            if n <= 0 {
                break;
            }
            if tty_tx.send(buf[..n as usize].to_vec()).is_err() {
                break;
            }
        }
    });

    let mut parser = InputParser::new();
    let mut renderer = TuiRenderer::default();
    let mut esc_deadline: Option<tokio::time::Instant> = None;

    loop {
        let esc_sleep = async {
            if let Some(dl) = esc_deadline {
                tokio::time::sleep_until(dl).await;
            } else {
                std::future::pending::<()>().await;
            }
        };

        tokio::select! {
            _ = sig_quit_rx.recv() => {
                let _ = conn.send(&ClientRequest::DetachWindow).await;
                break;
            }
            _ = resize_rx.recv() => {
                if let Ok(m) = guard.metrics() {
                    let _ = conn.send(&ClientRequest::ResizeWindow {
                        cols: m.cols,
                        rows: m.rows,
                        cell_w: m.cell_w,
                        cell_h: m.cell_h,
                        dpr: 2.0,
                    }).await;
                }
            }
            maybe_bytes = tty_rx.recv() => {
                let Some(bytes) = maybe_bytes else {
                    break;
                };
                for parsed in parser.feed(&bytes) {
                    send_parsed_input(&mut conn, parsed).await?;
                }
                esc_deadline = if parser.has_pending_escape() {
                    Some(tokio::time::Instant::now() + Duration::from_millis(25))
                } else {
                    None
                };
            }
            _ = esc_sleep => {
                esc_deadline = None;
                if let Some(parsed) = parser.flush_pending_escape() {
                    send_parsed_input(&mut conn, parsed).await?;
                }
            }
            maybe_ev = conn.recv() => {
                let Some(ev) = maybe_ev? else {
                    break;
                };
                match ev {
                    DaemonEvent::WindowAttached { snapshot, .. } | DaemonEvent::RenderState(snapshot) => {
                        let seq = renderer.render(&snapshot);
                        guard.write_frame(seq.as_bytes())?;
                    }
                    DaemonEvent::FrameReady {
                        buffer_id,
                        shm_name,
                        width_px,
                        height_px,
                        seq,
                        ..
                    } => {
                        renderer.on_frame_ready(buffer_id, shm_name.clone(), width_px, height_px, seq);
                        if let Some(snap) = renderer.last_snapshot().cloned() {
                            let out = renderer.render(&snap);
                            guard.write_frame(out.as_bytes())?;
                        }
                        let _ = conn.send(&ClientRequest::AckFrame { buffer_id, seq, shm_name }).await;
                    }
                    DaemonEvent::ClipboardCopy { text, osc52 } => {
                        if osc52 {
                            let seq = encode_osc52_copy(&text);
                            guard.write_frame(seq.as_bytes())?;
                        }
                    }
                    DaemonEvent::SetMouseCapture { enabled } => {
                        guard.set_mouse_capture(enabled)?;
                    }
                    DaemonEvent::Shutdown { .. } => break,
                    _ => {}
                }
            }
        }
    }

    drop(guard);
    Ok(())
}

async fn send_parsed_input(conn: &mut DaemonRpcConn, parsed: ParsedTerminalInput) -> Result<()> {
    match parsed {
        ParsedTerminalInput::Key(k) => conn.send(&ClientRequest::KeyInput(k)).await,
        ParsedTerminalInput::Text(text) | ParsedTerminalInput::Paste(text) => {
            conn.send(&ClientRequest::TextInput { text }).await
        }
        ParsedTerminalInput::Mouse(m) => conn.send(&ClientRequest::MouseInput(m)).await,
        ParsedTerminalInput::Focus(focused) => {
            conn.send(&ClientRequest::FocusChanged { focused }).await
        }
    }
}
