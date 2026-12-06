use std::io::{self, Write};
use std::os::fd::RawFd;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TerminalMetrics {
    pub cols: u16,
    pub rows: u16,
    pub xpixel: u16,
    pub ypixel: u16,
    pub cell_w: u16,
    pub cell_h: u16,
}

static ORIG_TERMIOS: Mutex<Option<(RawFd, libc::termios)>> = Mutex::new(None);
static RESTORED: AtomicBool = AtomicBool::new(false);

const EXIT_RESTORE_SEQ: &[u8] = concat!(
    "\x1b[?1000;1002;1003;1006;1016l",
    "\x1b[?2004l",
    "\x1b[?1004l",
    "\x1b[<u",
    "\x1b_Ga=d,d=A,q=2\x1b\\",
    "\x1b[?1049l",
    "\x1b[?25h",
)
.as_bytes();

/// Restores terminal state idempotently (safe for Drop, panic hook, and signal handlers).
pub fn restore_terminal_now() {
    if RESTORED.swap(true, Ordering::SeqCst) {
        return;
    }
    if let Ok(mut guard) = ORIG_TERMIOS.lock()
        && let Some((fd, orig)) = guard.take()
    {
        unsafe {
            let _ = libc::write(
                fd,
                EXIT_RESTORE_SEQ.as_ptr().cast::<libc::c_void>(),
                EXIT_RESTORE_SEQ.len(),
            );
            libc::tcsetattr(fd, libc::TCSAFLUSH, &orig);
        }
    }
}

/// RAII terminal raw-mode, alternate screen, and protocol guard.
pub struct TerminalGuard {
    tty_fd: RawFd,
}

impl TerminalGuard {
    pub fn enter(tty_fd: RawFd, mouse_on_start: bool) -> Result<(Self, TerminalMetrics)> {
        RESTORED.store(false, Ordering::SeqCst);

        let mut orig: libc::termios = unsafe { std::mem::zeroed() };
        if unsafe { libc::tcgetattr(tty_fd, &mut orig) } != 0 {
            anyhow::bail!("tcgetattr failed (is stdout/stdin attached to a TTY?)");
        }
        *ORIG_TERMIOS.lock().unwrap() = Some((tty_fd, orig));

        // Install panic cleanup hook.
        let prev_hook = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            restore_terminal_now();
            prev_hook(info);
        }));

        let mut raw = orig;
        unsafe {
            libc::cfmakeraw(&mut raw);
        }
        raw.c_cc[libc::VMIN] = 1;
        raw.c_cc[libc::VTIME] = 0;
        if unsafe { libc::tcsetattr(tty_fd, libc::TCSAFLUSH, &raw) } != 0 {
            anyhow::bail!("tcsetattr raw mode failed");
        }

        let guard = Self { tty_fd };

        // Query pixel geometry before enabling alternate screen.
        let metrics = query_metrics(tty_fd)?;

        // Probe Kitty graphics capability (`a=q`).
        if !probe_kitty_graphics(tty_fd)? {
            drop(guard);
            anyhow::bail!(
                "Terminal did not reply OK to Kitty graphics protocol probe (`a=q`).\n\
                 Sunami V1 requires Ghostty, Kitty, or WezTerm on macOS."
            );
        }

        // Enable alternate screen, hide cursor, Kitty keyboard (`1|2|8 = 11`),
        // bracketed paste (`2004`), and focus events (`1004`).
        let mut init = String::from("\x1b[?1049h\x1b[?25l\x1b[>11u\x1b[?2004h\x1b[?1004h");
        if mouse_on_start {
            init.push_str("\x1b[?1000;1002;1003;1006;1016h");
        }
        write_all_fd(tty_fd, init.as_bytes())?;

        Ok((guard, metrics))
    }

    pub fn set_mouse_capture(&self, enabled: bool) -> Result<()> {
        let seq = if enabled {
            b"\x1b[?1000;1002;1003;1006;1016h"
        } else {
            b"\x1b[?1000;1002;1003;1006;1016l"
        };
        write_all_fd(self.tty_fd, seq)
    }

    pub fn metrics(&self) -> Result<TerminalMetrics> {
        query_metrics(self.tty_fd)
    }

    pub fn write_frame(&self, bytes: &[u8]) -> Result<()> {
        write_all_fd(self.tty_fd, bytes)
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        restore_terminal_now();
    }
}

/// Spawns signal handler thread restoring terminal cleanly on SIGINT/SIGTERM/SIGHUP.
pub fn spawn_signal_watcher(
    resize_tx: tokio::sync::mpsc::UnboundedSender<()>,
    quit_tx: tokio::sync::mpsc::UnboundedSender<()>,
) -> Result<()> {
    let mut signals = signal_hook::iterator::Signals::new([
        signal_hook::consts::SIGWINCH,
        signal_hook::consts::SIGINT,
        signal_hook::consts::SIGTERM,
        signal_hook::consts::SIGHUP,
    ])?;
    std::thread::spawn(move || {
        for sig in signals.forever() {
            match sig {
                signal_hook::consts::SIGWINCH => {
                    let _ = resize_tx.send(());
                }
                _ => {
                    restore_terminal_now();
                    let _ = quit_tx.send(());
                    break;
                }
            }
        }
    });
    Ok(())
}

pub fn query_metrics(tty_fd: RawFd) -> Result<TerminalMetrics> {
    let mut ws: libc::winsize = unsafe { std::mem::zeroed() };
    if unsafe { libc::ioctl(tty_fd, libc::TIOCGWINSZ, &mut ws) } != 0 {
        anyhow::bail!("ioctl(TIOCGWINSZ) failed: {}", io::Error::last_os_error());
    }
    let cols = ws.ws_col.max(1);
    let rows = ws.ws_row.max(2);
    let mut xpixel = ws.ws_xpixel;
    let mut ypixel = ws.ws_ypixel;
    let mut cell_w = 0u16;
    let mut cell_h = 0u16;

    if xpixel > 0 && ypixel > 0 {
        cell_w = (xpixel / cols).max(1);
        cell_h = (ypixel / rows).max(1);
    } else {
        // Fallback: query cell pixel dimensions via CSI 16 t (`\x1b[6;<h>;<w>t`).
        if let Some((h, w)) = query_csi_pair(tty_fd, b"\x1b[16t", "6;") {
            cell_h = h.max(1);
            cell_w = w.max(1);
            xpixel = cell_w.saturating_mul(cols);
            ypixel = cell_h.saturating_mul(rows);
        } else if let Some((h, w)) = query_csi_pair(tty_fd, b"\x1b[14t", "4;") {
            ypixel = h.max(rows);
            xpixel = w.max(cols);
            cell_w = (xpixel / cols).max(1);
            cell_h = (ypixel / rows).max(1);
        }
    }

    if cell_w == 0 || cell_h == 0 {
        anyhow::bail!(
            "Could not obtain terminal cell pixel dimensions via TIOCGWINSZ or CSI 16t/14t.\n\
             Sunami requires a pixel-capable Kitty graphics terminal (Ghostty, Kitty, or WezTerm)."
        );
    }

    Ok(TerminalMetrics {
        cols,
        rows,
        xpixel,
        ypixel,
        cell_w,
        cell_h,
    })
}

fn query_csi_pair(tty_fd: RawFd, query: &[u8], expected_prefix: &str) -> Option<(u16, u16)> {
    write_all_fd(tty_fd, query).ok()?;
    let reply = read_fd_until(tty_fd, Duration::from_millis(250), |buf| buf.ends_with(b"t"));
    let s = std::str::from_utf8(&reply).ok()?;
    let idx = s.find("\x1b[")?;
    let body = s[idx + 2..].strip_suffix('t')?;
    let rest = body.strip_prefix(expected_prefix)?;
    let (h, w) = rest.split_once(';')?;
    Some((h.parse().ok()?, w.parse().ok()?))
}

fn probe_kitty_graphics(tty_fd: RawFd) -> Result<bool> {
    write_all_fd(tty_fd, b"\x1b_Gi=1,s=1,v=1,a=q,t=d;AAAA\x1b\\")
        .context("failed to write Kitty graphics query")?;
    let reply = read_fd_until(tty_fd, Duration::from_millis(300), |buf| {
        buf.windows(2).any(|w| w == b"\x1b\\")
    });
    let text = String::from_utf8_lossy(&reply);
    Ok(text.contains("_Gi=1;OK"))
}

fn read_fd_until<F>(fd: RawFd, timeout: Duration, done: F) -> Vec<u8>
where
    F: Fn(&[u8]) -> bool,
{
    let deadline = Instant::now() + timeout;
    let mut out = Vec::new();
    let mut byte = [0u8; 64];
    loop {
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        let rem_ms = (deadline - now).as_millis().min(i32::MAX as u128) as i32;
        let mut pfd = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        let rc = unsafe { libc::poll(&mut pfd, 1, rem_ms) };
        if rc <= 0 {
            break;
        }
        let n = unsafe { libc::read(fd, byte.as_mut_ptr().cast::<libc::c_void>(), byte.len()) };
        if n <= 0 {
            break;
        }
        out.extend_from_slice(&byte[..n as usize]);
        if done(&out) {
            break;
        }
    }
    out
}

fn write_all_fd(fd: RawFd, mut data: &[u8]) -> Result<()> {
    while !data.is_empty() {
        let n = unsafe { libc::write(fd, data.as_ptr().cast::<libc::c_void>(), data.len()) };
        if n < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err.into());
        }
        data = &data[n as usize..];
    }
    let _ = io::stdout().flush();
    Ok(())
}

/// Keeps helper method signatures aligned when tests construct mock frames without TTY.
pub fn format_unsupported_terminal_message() -> &'static str {
    "Unsupported terminal: Ghostty, Kitty, or WezTerm on macOS required."
}
