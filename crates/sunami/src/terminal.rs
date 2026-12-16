use std::ffi::CString;
use std::io;
use std::os::fd::{AsRawFd, RawFd};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, Once};
use std::time::{Duration, Instant};

use anyhow::Result;
use base64::{Engine as _, engine::general_purpose::STANDARD};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TerminalMetrics {
    pub cols: u16,
    pub rows: u16,
    pub xpixel: u16,
    pub ypixel: u16,
    pub cell_w: u16,
    pub cell_h: u16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Wrapper {
    #[default]
    None,
    Tmux,
}

impl Wrapper {
    pub fn relayed(self) -> bool {
        self != Wrapper::None
    }

    pub fn wrap(self, seq: &[u8]) -> Vec<u8> {
        match self {
            Wrapper::None => seq.to_vec(),
            Wrapper::Tmux => {
                let mut out = Vec::with_capacity(seq.len() + 16);
                out.extend_from_slice(b"\x1bPtmux;");
                for &b in seq {
                    if b == 0x1b {
                        out.push(0x1b);
                    }
                    out.push(b);
                }
                out.extend_from_slice(b"\x1b\\");
                out
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TerminalIdentity {
    Ghostty { version: (u32, u32, u32) },
    Kitty { version: (u32, u32, u32) },
    WezTerm,
    #[default]
    Unknown,
}

impl TerminalIdentity {
    pub fn deletes_before_replace(self) -> bool {
        matches!(self, TerminalIdentity::Ghostty { .. })
    }

    pub fn transient_images(self) -> bool {
        matches!(self, TerminalIdentity::Kitty { version } if version >= (0, 48, 0))
    }

    pub fn takes_patches(self) -> bool {
        match self {
            TerminalIdentity::Ghostty { version } => version >= (1, 2, 0),
            TerminalIdentity::Kitty { .. } => true,
            TerminalIdentity::WezTerm | TerminalIdentity::Unknown => false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GraphicsTransport {
    #[default]
    Shared,
    File,
    Inline,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TerminalCapabilities {
    pub identity: TerminalIdentity,
    pub transport: GraphicsTransport,
    pub wrapper: Wrapper,
    pub kitty_keyboard: bool,
    pub mouse_pixels: bool,
}

impl TerminalCapabilities {
    pub fn native_progress(self) -> bool {
        !self.wrapper.relayed()
            && match self.identity {
                TerminalIdentity::Ghostty { version } => version >= (1, 2, 0),
                TerminalIdentity::Kitty { version } => version >= (0, 47, 0),
                _ => false,
            }
    }
}

pub(crate) const CLEAR_PROGRESS: &str = "\x1b]9;4;0\x1b\\";
const RESTORE_POINTER: &[u8] = b"\x1b]22;text\x1b\\";

struct RestoreState {
    read_fd: RawFd,
    write_fd: RawFd,
    orig: libc::termios,
    kitty_keyboard: bool,
    native_progress: bool,
    pointer_active: bool,
    wrapper: Wrapper,
}

static ORIG_TERMIOS: Mutex<Option<RestoreState>> = Mutex::new(None);
static RESTORED: AtomicBool = AtomicBool::new(false);
static PANIC_HOOK_ONCE: Once = Once::new();

// Matches tmux extended-keys re-encoding of ESC \ in probe replies.
const PROBE_REPLY_ENDS: [&[u8]; 3] = [b"\x1b\\", b"\x1b[27;3;92~", b"\x1b[92;3u"];

/// Restores terminal state idempotently (safe for Drop, panic hook, and signal handlers).
pub fn restore_terminal_now() {
    if RESTORED.swap(true, Ordering::SeqCst) {
        return;
    }
    if let Ok(mut guard) = ORIG_TERMIOS.lock()
        && let Some(state) = guard.take()
    {
        let mut seq = Vec::with_capacity(160);
        seq.extend_from_slice(
            b"\x1b[?1016l\x1b[?1006l\x1b[?1003l\x1b[?2004l\x1b[?1004l\x1b[?2048l",
        );
        if state.kitty_keyboard {
            seq.extend_from_slice(b"\x1b[<u");
        } else {
            seq.extend_from_slice(b"\x1b[>4;0m");
        }
        if state.native_progress {
            seq.extend_from_slice(CLEAR_PROGRESS.as_bytes());
        }
        if state.pointer_active {
            seq.extend_from_slice(RESTORE_POINTER);
        }
        seq.extend_from_slice(&state.wrapper.wrap(b"\x1b_Ga=d,d=A,q=2\x1b\\"));
        seq.extend_from_slice(b"\x1b[?1049l\x1b[?25h");
        let _ = write_all_fd(state.write_fd, &seq);
        unsafe {
            libc::tcsetattr(state.read_fd, libc::TCSAFLUSH, &state.orig);
        }
    }
}

/// RAII terminal raw-mode, alternate screen, and protocol guard.
pub struct TerminalGuard {
    read_fd: RawFd,
    write_fd: RawFd,
    caps: TerminalCapabilities,
    exact_cell: Option<(u16, u16)>,
    _owned_tty: Option<std::fs::File>,
}

impl TerminalGuard {
    pub fn enter() -> Result<(Self, TerminalMetrics, TerminalCapabilities, Vec<u8>)> {
        if let Ok(tty) = std::fs::File::options().read(true).write(true).open("/dev/tty") {
            let fd = tty.as_raw_fd();
            Self::enter_with_fds_inner(fd, fd, Some(tty))
        } else {
            let read_fd = io::stdin().as_raw_fd();
            let write_fd = io::stdout().as_raw_fd();
            Self::enter_with_fds(read_fd, write_fd)
        }
    }

    pub fn enter_with_fds(
        read_fd: RawFd,
        write_fd: RawFd,
    ) -> Result<(Self, TerminalMetrics, TerminalCapabilities, Vec<u8>)> {
        Self::enter_with_fds_inner(read_fd, write_fd, None)
    }

    fn enter_with_fds_inner(
        read_fd: RawFd,
        write_fd: RawFd,
        owned_tty: Option<std::fs::File>,
    ) -> Result<(Self, TerminalMetrics, TerminalCapabilities, Vec<u8>)> {
        RESTORED.store(false, Ordering::SeqCst);

        let mut orig: libc::termios = unsafe { std::mem::zeroed() };
        if unsafe { libc::tcgetattr(read_fd, &mut orig) } != 0 {
            anyhow::bail!("tcgetattr failed (is terminal attached to a TTY?)");
        }

        let wrapper = if std::env::var_os("TMUX").is_some_and(|v| !v.is_empty()) {
            Wrapper::Tmux
        } else {
            Wrapper::None
        };

        *ORIG_TERMIOS.lock().unwrap() = Some(RestoreState {
            read_fd,
            write_fd,
            orig,
            kitty_keyboard: false,
            native_progress: false,
            pointer_active: false,
            wrapper,
        });

        PANIC_HOOK_ONCE.call_once(|| {
            let prev_hook = std::panic::take_hook();
            std::panic::set_hook(Box::new(move |info| {
                restore_terminal_now();
                prev_hook(info);
            }));
        });

        let mut raw = orig;
        unsafe {
            libc::cfmakeraw(&mut raw);
        }
        raw.c_cc[libc::VMIN] = 1;
        raw.c_cc[libc::VTIME] = 0;
        if unsafe { libc::tcsetattr(read_fd, libc::TCSAFLUSH, &raw) } != 0 {
            anyhow::bail!("tcsetattr raw mode failed");
        }

        let mut guard = Self {
            read_fd,
            write_fd,
            caps: TerminalCapabilities {
                wrapper,
                ..TerminalCapabilities::default()
            },
            exact_cell: None,
            _owned_tty: owned_tty,
        };

        let mut pending = Vec::new();
        let (metrics, exact_cell) =
            query_metrics_with_probe(read_fd, write_fd, wrapper, &mut pending)?;
        guard.exact_cell = exact_cell;

        // Enter alternate screen, hide cursor, enable bracketed paste (2004),
        // focus reporting (1004), and in-band window resize reports (2048).
        write_all_fd(
            write_fd,
            b"\x1b[?1049h\x1b[?25l\x1b[?2004h\x1b[?1004h\x1b[?2048h",
        )?;

        let identity = probe_identity(read_fd, write_fd, wrapper, &mut pending)?;
        let Some(transport) = probe_graphics_transport(read_fd, write_fd, wrapper, &mut pending)?
        else {
            drop(guard);
            anyhow::bail!(
                "Terminal did not reply OK to Kitty graphics protocol probe (`t=s`/`t=f`/`t=d`).\n\
                 Sunami requires Ghostty, Kitty, or WezTerm on macOS."
            );
        };

        let kitty_keyboard = probe_kitty_keyboard(read_fd, write_fd, &mut pending)?;
        if kitty_keyboard {
            // Enable disambiguate + report event types + alternate keys + all keys + associated text (1|2|4|8|16 = 31).
            write_all_fd(write_fd, b"\x1b[>31u")?;
        } else {
            // Fallback: xterm modifyOtherKeys level 2.
            write_all_fd(write_fd, b"\x1b[>4;2m")?;
        }

        let mouse_pixels = if wrapper.relayed() {
            false
        } else {
            probe_mouse_pixels(read_fd, write_fd, &mut pending)?
        };

        let caps = TerminalCapabilities {
            identity,
            transport,
            wrapper,
            kitty_keyboard,
            mouse_pixels,
        };
        if let Ok(mut st) = ORIG_TERMIOS.lock()
            && let Some(ref mut s) = *st
        {
            s.kitty_keyboard = kitty_keyboard;
            s.native_progress = caps.native_progress();
        }
        guard.caps = caps;

        Ok((guard, metrics, caps, pending))
    }

    pub fn read_fd(&self) -> RawFd {
        self.read_fd
    }

    pub fn write_fd(&self) -> RawFd {
        self.write_fd
    }

    pub fn capabilities(&self) -> TerminalCapabilities {
        self.caps
    }

    pub fn set_mouse_capture(&self, enabled: bool) -> Result<()> {
        // DEC 1003 includes clicks and drags. 1000 and 1002 select competing
        // tracking modes that don't report motion without a button held.
        let seq: &[u8] = match (enabled, self.caps.mouse_pixels) {
            (true, true) => b"\x1b[?1003h\x1b[?1006h\x1b[?1016h",
            (true, false) => b"\x1b[?1003h\x1b[?1006h",
            (false, true) => b"\x1b[?1016l\x1b[?1006l\x1b[?1003l",
            (false, false) => b"\x1b[?1006l\x1b[?1003l",
        };
        write_all_fd(self.write_fd, seq)?;
        if !self.caps.wrapper.relayed()
            && matches!(self.caps.identity, TerminalIdentity::Ghostty { .. } | TerminalIdentity::Kitty { .. })
            && let Some(state) = ORIG_TERMIOS.lock().unwrap().as_mut()
            && state.pointer_active != enabled
        {
            state.pointer_active = enabled;
            write_all_fd(self.write_fd, if enabled { b"\x1b]22;default\x1b\\" } else { RESTORE_POINTER })?;
        }
        Ok(())
    }

    pub fn set_pointer_shape(&self, cursor: &str) -> Result<()> {
        if !ORIG_TERMIOS.lock().unwrap().as_ref().is_some_and(|state| state.pointer_active) {
            return Ok(());
        }
        let shape = self.caps.identity.pointer_shape(cursor);
        write_all_fd(self.write_fd, format!("\x1b]22;{shape}\x1b\\").as_bytes())
    }

    pub fn metrics(&self) -> Result<TerminalMetrics> {
        read_winsize_metrics(self.read_fd, self.exact_cell)
    }

    pub fn write_frame(&self, bytes: &[u8]) -> Result<()> {
        write_all_fd(self.write_fd, bytes)
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        restore_terminal_now();
    }
}

impl TerminalIdentity {
    pub(crate) fn pointer_shape(self, cursor: &str) -> &str {
        let ghostty = cfg!(target_os = "macos") && matches!(self, Self::Ghostty { .. });
        match cursor {
            // Chromium calls the link cursor "hand" and the ordinary arrow "pointer".
            "hand" => "pointer",
            "col-resize" => "ew-resize",
            "row-resize" => "ns-resize",
            "nodrop" | "no-drop" => "no-drop",
            // Ghostty on macOS falls back to an arrow for diagonal resize cursors.
            "nw-resize" | "ne-resize" if ghostty => "n-resize",
            "sw-resize" | "se-resize" if ghostty => "s-resize",
            "nesw-resize" | "nwse-resize" if ghostty => "ns-resize",
            "text" | "vertical-text" | "crosshair" | "move" | "grab" | "grabbing"
            | "not-allowed" | "help" | "wait" | "progress" | "copy" | "alias" | "cell"
            | "zoom-in" | "zoom-out" | "context-menu" | "ew-resize" | "ns-resize"
            | "e-resize" | "w-resize" | "n-resize" | "s-resize" | "ne-resize" | "nw-resize"
            | "se-resize" | "sw-resize" | "nesw-resize" | "nwse-resize" | "all-scroll" => cursor,
            _ if cursor.ends_with("-panning") => "all-scroll",
            _ => "default",
        }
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

fn read_winsize(fd: RawFd) -> Result<libc::winsize> {
    let mut ws: libc::winsize = unsafe { std::mem::zeroed() };
    loop {
        if unsafe { libc::ioctl(fd, libc::TIOCGWINSZ, &mut ws) } == 0 {
            return Ok(ws);
        }
        let err = io::Error::last_os_error();
        if err.kind() != io::ErrorKind::Interrupted {
            anyhow::bail!("ioctl(TIOCGWINSZ) failed: {err}");
        }
    }
}

fn read_winsize_metrics(fd: RawFd, exact_cell: Option<(u16, u16)>) -> Result<TerminalMetrics> {
    let ws = read_winsize(fd)?;
    let cols = ws.ws_col.max(1);
    let rows = ws.ws_row.max(2);
    let ws_cell = winsize_cell(&ws, cols, rows);

    let (cell_w, cell_h, is_exact) = if let Some(exact) = exact_cell {
        if contradicts_cell(ws_cell, exact) {
            let (w, h) = ws_cell.unwrap_or(exact);
            (w, h, false)
        } else {
            (exact.0, exact.1, true)
        }
    } else if let Some((w, h)) = ws_cell {
        (w, h, false)
    } else {
        anyhow::bail!(
            "Could not obtain terminal cell pixel dimensions via TIOCGWINSZ or CSI 16t/14t."
        );
    };

    let (xpixel, ypixel) = snap_window_pixels(
        cols,
        rows,
        ws.ws_xpixel,
        ws.ws_ypixel,
        cell_w,
        cell_h,
        is_exact,
    );
    Ok(TerminalMetrics {
        cols,
        rows,
        xpixel,
        ypixel,
        cell_w,
        cell_h,
    })
}

fn query_metrics_with_probe(
    read_fd: RawFd,
    write_fd: RawFd,
    wrapper: Wrapper,
    pending: &mut Vec<u8>,
) -> Result<(TerminalMetrics, Option<(u16, u16)>)> {
    let ws = read_winsize(read_fd)?;
    let cols = ws.ws_col.max(1);
    let rows = ws.ws_row.max(2);
    let ws_cell = winsize_cell(&ws, cols, rows);
    let timeout = if wrapper.relayed() { 400 } else { 250 };

    let mut exact_cell = None;
    let mut cell_w = 0u16;
    let mut cell_h = 0u16;

    if !wrapper.relayed()
        && write_all_fd(write_fd, b"\x1b[16t\x1b[c").is_ok()
        && let Some(Some((h, w))) = read_report(read_fd, pending, Duration::from_millis(timeout), |buf| {
            if let Some((h, w, range)) = find_csi_pair(buf, b"\x1b[6;") {
                return Some((Some((h, w)), range));
            }
            if let Some(range) = find_da1(buf) {
                return Some((None, range));
            }
            None
        })?
    {
        consume_trailing_da1(read_fd, pending);
        let candidate = (w.max(1), h.max(1));
        if !contradicts_cell(ws_cell, candidate) {
            exact_cell = Some(candidate);
            cell_w = candidate.0;
            cell_h = candidate.1;
        }
    }

    if cell_w == 0 || cell_h == 0 {
        if let Some((w, h)) = ws_cell {
            cell_w = w;
            cell_h = h;
        } else if write_all_fd(write_fd, b"\x1b[14t\x1b[c").is_ok()
            && let Some(Some((h, w))) =
                read_report(read_fd, pending, Duration::from_millis(timeout), |buf| {
                    if let Some((h, w, range)) = find_csi_pair(buf, b"\x1b[4;") {
                        return Some((Some((h, w)), range));
                    }
                    if let Some(range) = find_da1(buf) {
                        return Some((None, range));
                    }
                    None
                })?
        {
            consume_trailing_da1(read_fd, pending);
            cell_w = (w.max(cols) / cols).max(1);
            cell_h = (h.max(rows) / rows).max(1);
        }
    }

    if cell_w == 0 || cell_h == 0 {
        anyhow::bail!(
            "Could not obtain terminal cell pixel dimensions via TIOCGWINSZ or CSI 16t/14t.\n\
             Sunami requires a pixel-capable Kitty graphics terminal (Ghostty, Kitty, or WezTerm)."
        );
    }

    let (xpixel, ypixel) = snap_window_pixels(
        cols,
        rows,
        ws.ws_xpixel,
        ws.ws_ypixel,
        cell_w,
        cell_h,
        exact_cell.is_some(),
    );
    Ok((
        TerminalMetrics {
            cols,
            rows,
            xpixel,
            ypixel,
            cell_w,
            cell_h,
        },
        exact_cell,
    ))
}

fn winsize_cell(ws: &libc::winsize, cols: u16, rows: u16) -> Option<(u16, u16)> {
    if ws.ws_xpixel > 0 && ws.ws_ypixel > 0 {
        Some(((ws.ws_xpixel / cols).max(1), (ws.ws_ypixel / rows).max(1)))
    } else {
        None
    }
}

pub fn contradicts_cell(ws_cell: Option<(u16, u16)>, reported: (u16, u16)) -> bool {
    ws_cell.is_some_and(|(w, h)| {
        u32::from(w) * 2 >= u32::from(reported.0) * 3
            && u32::from(h) * 2 >= u32::from(reported.1) * 3
    })
}

fn snap_window_pixels(
    cols: u16,
    rows: u16,
    ws_xpixel: u16,
    ws_ypixel: u16,
    cell_w: u16,
    cell_h: u16,
    exact: bool,
) -> (u16, u16) {
    let mut w = cols.saturating_mul(cell_w);
    let mut h = rows.saturating_mul(cell_h);
    if !exact {
        if ws_xpixel > 0 {
            w = w.min((ws_xpixel / cell_w).saturating_mul(cell_w));
        }
        if ws_ypixel > 0 {
            h = h.min((ws_ypixel / cell_h).saturating_mul(cell_h));
        }
    }
    (w.max(cell_w), h.max(cell_h))
}

fn probe_identity(
    read_fd: RawFd,
    write_fd: RawFd,
    wrapper: Wrapper,
    pending: &mut Vec<u8>,
) -> Result<TerminalIdentity> {
    if wrapper.relayed() {
        return Ok(TerminalIdentity::Unknown);
    }

    write_all_fd(write_fd, b"\x1b[>0q\x1b[c")?;
    let id = match read_report(read_fd, pending, Duration::from_millis(200), |buf| {
        if let Some((identity, range)) = find_xtversion(buf) {
            return Some((Some(identity), range));
        }
        if let Some(range) = find_da1(buf) {
            return Some((None, range));
        }
        None
    })?
    .flatten()
    {
        Some(identity) => {
            consume_trailing_da1(read_fd, pending);
            identity
        }
        None => TerminalIdentity::Unknown,
    };

    if id != TerminalIdentity::Unknown {
        return Ok(id);
    }

    if std::env::var("TERM_PROGRAM").as_deref() == Ok("ghostty") {
        let version = std::env::var("TERM_PROGRAM_VERSION")
            .map(|v| parse_version(&v))
            .unwrap_or((1, 2, 0));
        return Ok(TerminalIdentity::Ghostty { version });
    }
    if std::env::var("TERM_PROGRAM").as_deref() == Ok("WezTerm") {
        return Ok(TerminalIdentity::WezTerm);
    }

    Ok(TerminalIdentity::Unknown)
}

fn probe_graphics_transport(
    read_fd: RawFd,
    write_fd: RawFd,
    wrapper: Wrapper,
    pending: &mut Vec<u8>,
) -> Result<Option<GraphicsTransport>> {
    if let Ok(forced) = std::env::var("SUNAMI_FRAMES") {
        match forced.trim().to_ascii_lowercase().as_str() {
            "shm" | "shared" => return Ok(Some(GraphicsTransport::Shared)),
            "file" => return Ok(Some(GraphicsTransport::File)),
            "inline" => return Ok(Some(GraphicsTransport::Inline)),
            _ => {}
        }
    }

    let timeout = Duration::from_millis(if wrapper.relayed() { 800 } else { 300 });

    if !wrapper.relayed() && probe_shm_transport(read_fd, write_fd, wrapper, pending, timeout)? {
        return Ok(Some(GraphicsTransport::Shared));
    }
    if !wrapper.relayed() && probe_file_transport(read_fd, write_fd, wrapper, pending, timeout)? {
        return Ok(Some(GraphicsTransport::File));
    }
    if probe_inline_transport(read_fd, write_fd, wrapper, pending, timeout)? {
        return Ok(Some(GraphicsTransport::Inline));
    }
    Ok(None)
}

fn probe_shm_transport(
    read_fd: RawFd,
    write_fd: RawFd,
    wrapper: Wrapper,
    pending: &mut Vec<u8>,
    timeout: Duration,
) -> Result<bool> {
    let name = format!("/sn_p_{:x}", std::process::id());
    if create_probe_shm(&name, &[0, 0, 0, 255]).is_err() {
        return Ok(false);
    }
    let payload = STANDARD.encode(name.as_bytes());
    let seq = format!("\x1b_Gi=299,a=q,t=s,f=32,s=1,v=1;{payload}\x1b\\");
    let mut packet = wrapper.wrap(seq.as_bytes());
    packet.extend_from_slice(b"\x1b[c");
    write_all_fd(write_fd, &packet)?;

    let ok = wait_kitty_probe_reply(read_fd, pending, timeout, b"Gi=299;")?;
    unlink_shm_quiet(&name);
    Ok(ok)
}

fn probe_file_transport(
    read_fd: RawFd,
    write_fd: RawFd,
    wrapper: Wrapper,
    pending: &mut Vec<u8>,
    timeout: Duration,
) -> Result<bool> {
    let path = std::env::temp_dir().join(format!("sunami-probe-{}.rgba", std::process::id()));
    if std::fs::write(&path, [0u8, 0, 0, 255]).is_err() {
        return Ok(false);
    }
    let name = path.to_string_lossy();
    let payload = STANDARD.encode(name.as_bytes());
    let seq = format!("\x1b_Gi=300,a=q,t=f,f=32,s=1,v=1;{payload}\x1b\\");
    let mut packet = wrapper.wrap(seq.as_bytes());
    packet.extend_from_slice(b"\x1b[c");
    write_all_fd(write_fd, &packet)?;

    let ok = wait_kitty_probe_reply(read_fd, pending, timeout, b"Gi=300;")?;
    let _ = std::fs::remove_file(&path);
    Ok(ok)
}

fn probe_inline_transport(
    read_fd: RawFd,
    write_fd: RawFd,
    wrapper: Wrapper,
    pending: &mut Vec<u8>,
    timeout: Duration,
) -> Result<bool> {
    let payload = STANDARD.encode([0u8, 0, 0, 255]);
    let seq = format!("\x1b_Gi=301,a=q,t=d,f=32,s=1,v=1;{payload}\x1b\\");
    let mut packet = wrapper.wrap(seq.as_bytes());
    packet.extend_from_slice(b"\x1b[c");
    write_all_fd(write_fd, &packet)?;

    wait_kitty_probe_reply(read_fd, pending, timeout, b"Gi=301;")
}

fn wait_kitty_probe_reply(
    read_fd: RawFd,
    pending: &mut Vec<u8>,
    timeout: Duration,
    needle: &[u8],
) -> Result<bool> {
    let ans = read_report(read_fd, pending, timeout, |buf| {
        if let Some((ok, range)) = parse_kitty_probe_reply(buf, needle) {
            return Some((Some(ok), range));
        }
        if let Some(range) = find_da1(buf) {
            return Some((None, range));
        }
        None
    })?;
    if matches!(ans, Some(Some(_))) {
        consume_trailing_da1(read_fd, pending);
    }
    Ok(ans.flatten().unwrap_or(false))
}

fn probe_kitty_keyboard(
    read_fd: RawFd,
    write_fd: RawFd,
    pending: &mut Vec<u8>,
) -> Result<bool> {
    write_all_fd(write_fd, b"\x1b[?u\x1b[c")?;
    let supported = read_report(read_fd, pending, Duration::from_millis(200), |buf| {
        if let Some(range) = find_kitty_keyboard_reply(buf) {
            return Some((true, range));
        }
        if let Some(range) = find_da1(buf) {
            return Some((false, range));
        }
        None
    })?
    .unwrap_or(false);
    if supported {
        consume_trailing_da1(read_fd, pending);
    }
    Ok(supported)
}

fn probe_mouse_pixels(
    read_fd: RawFd,
    write_fd: RawFd,
    pending: &mut Vec<u8>,
) -> Result<bool> {
    // Enable 1016 temporarily so supporting terminals answer `;1$y` or `;3$y`.
    write_all_fd(write_fd, b"\x1b[?1016h\x1b[?1016$p\x1b[c")?;
    let supported = read_report(read_fd, pending, Duration::from_millis(200), |buf| {
        if let Some((on, range)) = parse_decrqm(buf, b"1016") {
            return Some((on, range));
        }
        if let Some(range) = find_da1(buf) {
            return Some((false, range));
        }
        None
    })?
    .unwrap_or(false);
    if supported {
        consume_trailing_da1(read_fd, pending);
    }
    write_all_fd(write_fd, b"\x1b[?1016l")?;
    Ok(supported)
}

fn consume_trailing_da1(read_fd: RawFd, pending: &mut Vec<u8>) {
    if let Some(range) = find_da1(pending) {
        pending.drain(range);
        return;
    }
    let _ = read_report(read_fd, pending, Duration::from_millis(20), |buf| {
        find_da1(buf).map(|r| ((), r))
    });
}

fn read_report<T>(
    read_fd: RawFd,
    pending: &mut Vec<u8>,
    timeout: Duration,
    mut parse: impl FnMut(&[u8]) -> Option<(T, std::ops::Range<usize>)>,
) -> Result<Option<T>> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some((val, range)) = parse(pending) {
            pending.drain(range);
            return Ok(Some(val));
        }
        let now = Instant::now();
        if now >= deadline || pending.len() > 8192 {
            return Ok(None);
        }
        if read_fd < 0 || (read_fd as usize) >= libc::FD_SETSIZE {
            anyhow::bail!("read_fd out of FD_SETSIZE range for select");
        }
        let rem = deadline.saturating_duration_since(now);
        let mut tv = libc::timeval {
            tv_sec: rem.as_secs() as libc::time_t,
            tv_usec: rem.subsec_micros() as libc::suseconds_t,
        };
        let mut rfds: libc::fd_set = unsafe { std::mem::zeroed() };
        unsafe {
            libc::FD_ZERO(&mut rfds);
            libc::FD_SET(read_fd, &mut rfds);
        }
        let rc = unsafe {
            libc::select(
                read_fd + 1,
                &mut rfds,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut tv,
            )
        };
        if rc < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err.into());
        }
        if rc == 0 || !unsafe { libc::FD_ISSET(read_fd, &rfds) } {
            return Ok(None);
        }
        let mut chunk = [0u8; 256];
        let n = unsafe { libc::read(read_fd, chunk.as_mut_ptr().cast::<libc::c_void>(), chunk.len()) };
        if n < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err.into());
        }
        if n == 0 {
            return Ok(None);
        }
        pending.extend_from_slice(&chunk[..n as usize]);
    }
}

pub fn parse_kitty_probe_reply(
    buf: &[u8],
    needle: &[u8],
) -> Option<(bool, std::ops::Range<usize>)> {
    let at = buf.windows(needle.len()).position(|w| w == needle)?;
    let start = buf[..at].iter().rposition(|&b| b == 0x1b)?;
    let body = &buf[at + needle.len()..];
    let end = PROBE_REPLY_ENDS
        .iter()
        .filter_map(|close| {
            let pos = body.windows(close.len()).position(|w| w == *close)?;
            Some(pos + close.len())
        })
        .min()?;
    Some((body.starts_with(b"OK"), start..at + needle.len() + end))
}

pub fn find_xtversion(buf: &[u8]) -> Option<(TerminalIdentity, std::ops::Range<usize>)> {
    let at = buf.windows(4).position(|w| w == b"\x1bP>|")?;
    let end_rel = buf[at + 4..].windows(2).position(|w| w == b"\x1b\\")?;
    let text = String::from_utf8_lossy(&buf[at + 4..at + 4 + end_rel]);
    let lower = text.to_ascii_lowercase();
    let identity = if lower.starts_with("ghostty") {
        TerminalIdentity::Ghostty {
            version: parse_version(&text),
        }
    } else if lower.starts_with("libghostty") {
        TerminalIdentity::Ghostty {
            version: (1, 2, 0),
        }
    } else if lower.starts_with("kitty") {
        TerminalIdentity::Kitty {
            version: parse_version(&text),
        }
    } else if lower.starts_with("wezterm") {
        TerminalIdentity::WezTerm
    } else {
        TerminalIdentity::Unknown
    };
    Some((identity, at..at + 4 + end_rel + 2))
}

fn parse_version(text: &str) -> (u32, u32, u32) {
    let digits: String = text
        .chars()
        .skip_while(|c| !c.is_ascii_digit())
        .take_while(|c| c.is_ascii_digit() || *c == '.')
        .collect();
    let mut parts = digits.split('.').map(|p| p.parse::<u32>().unwrap_or(0));
    (
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
    )
}

fn find_csi_pair(buf: &[u8], prefix: &[u8]) -> Option<(u16, u16, std::ops::Range<usize>)> {
    let mut at = 0;
    while let Some(pos) = buf[at..].windows(prefix.len()).position(|w| w == prefix) {
        let start = at + pos;
        let body_start = start + prefix.len();
        if let Some(end_rel) = buf[body_start..].iter().position(|&b| b == b't')
            && let Ok(body) = std::str::from_utf8(&buf[body_start..body_start + end_rel])
            && let Some((a, b)) = body.split_once(';')
            && let (Ok(v1), Ok(v2)) = (a.parse::<u16>(), b.parse::<u16>())
            && v1 > 0
            && v2 > 0
        {
            return Some((v1, v2, start..body_start + end_rel + 1));
        }
        at = body_start;
    }
    None
}

fn find_da1(buf: &[u8]) -> Option<std::ops::Range<usize>> {
    let mut at = 0;
    while let Some(pos) = buf[at..].windows(3).position(|w| w == b"\x1b[?") {
        let start = at + pos;
        let rest = &buf[start + 3..];
        if let Some(len) = rest.iter().position(|&b| (0x40..=0x7e).contains(&b))
            && rest[len] == b'c'
            && rest[..len].iter().all(|b| b.is_ascii_digit() || *b == b';')
        {
            return Some(start..start + 3 + len + 1);
        }
        at = start + 3;
    }
    None
}

fn find_kitty_keyboard_reply(buf: &[u8]) -> Option<std::ops::Range<usize>> {
    let mut at = 0;
    while let Some(pos) = buf[at..].windows(3).position(|w| w == b"\x1b[?") {
        let start = at + pos;
        let digits_start = start + 3;
        let digits_len = buf[digits_start..]
            .iter()
            .take_while(|b| b.is_ascii_digit())
            .count();
        let end = digits_start + digits_len;
        if digits_len > 0 && buf.get(end) == Some(&b'u') {
            return Some(start..end + 1);
        }
        at = digits_start;
    }
    None
}

fn parse_decrqm(buf: &[u8], mode: &[u8]) -> Option<(bool, std::ops::Range<usize>)> {
    let mut opening = Vec::with_capacity(4 + mode.len());
    opening.extend_from_slice(b"\x1b[?");
    opening.extend_from_slice(mode);
    opening.push(b';');

    let start = buf.windows(opening.len()).position(|w| w == opening)?;
    let ps_at = start + opening.len();
    let ps = *buf.get(ps_at)?;
    let end_rel = buf[ps_at + 1..].windows(2).position(|w| w == b"$y")?;
    let enabled = ps == b'1' || ps == b'3';
    Some((enabled, start..ps_at + 1 + end_rel + 2))
}

fn create_probe_shm(name: &str, data: &[u8]) -> io::Result<()> {
    let c_name = CString::new(name).map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
    unsafe {
        libc::shm_unlink(c_name.as_ptr());
    }
    let fd = unsafe {
        libc::shm_open(
            c_name.as_ptr(),
            libc::O_CREAT | libc::O_EXCL | libc::O_RDWR,
            0o600 as libc::c_uint,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let res = (|| -> io::Result<()> {
        if unsafe { libc::ftruncate(fd, data.len() as libc::off_t) } != 0 {
            return Err(io::Error::last_os_error());
        }
        let ptr = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                data.len(),
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                fd,
                0,
            )
        };
        if ptr == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        unsafe {
            std::ptr::copy_nonoverlapping(data.as_ptr(), ptr.cast::<u8>(), data.len());
            libc::munmap(ptr, data.len());
        }
        Ok(())
    })();
    unsafe {
        libc::close(fd);
    }
    if res.is_err() {
        unsafe {
            libc::shm_unlink(c_name.as_ptr());
        }
    }
    res
}

fn unlink_shm_quiet(name: &str) {
    if let Ok(c_name) = CString::new(name) {
        unsafe {
            libc::shm_unlink(c_name.as_ptr());
        }
    }
}

fn write_all_fd(fd: RawFd, mut data: &[u8]) -> Result<()> {
    while !data.is_empty() {
        let n = unsafe { libc::write(fd, data.as_ptr().cast::<libc::c_void>(), data.len()) };
        if n < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            if err.kind() == io::ErrorKind::WouldBlock {
                std::thread::sleep(Duration::from_micros(200));
                continue;
            }
            return Err(err.into());
        }
        data = &data[n as usize..];
    }
    Ok(())
}

/// Keeps helper method signatures aligned when tests construct mock frames without TTY.
pub fn format_unsupported_terminal_message() -> &'static str {
    "Unsupported terminal: Ghostty, Kitty, or WezTerm on macOS required."
}
