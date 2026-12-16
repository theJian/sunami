use std::os::fd::RawFd;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};

use sunami::terminal::{GraphicsTransport, TerminalGuard, TerminalIdentity};

struct EnvGuard {
    saved: Vec<(&'static str, Option<String>)>,
}

impl EnvGuard {
    fn clear(keys: &[&'static str]) -> Self {
        let mut saved = Vec::new();
        for &k in keys {
            saved.push((k, std::env::var(k).ok()));
            unsafe {
                std::env::remove_var(k);
            }
        }
        Self { saved }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        for (k, val) in self.saved.drain(..) {
            unsafe {
                match val {
                    Some(v) => std::env::set_var(k, v),
                    None => std::env::remove_var(k),
                }
            }
        }
    }
}

struct PtyPair {
    master: RawFd,
    slave: RawFd,
}

impl PtyPair {
    fn open(cols: u16, rows: u16, xpixel: u16, ypixel: u16) -> Self {
        let mut master: RawFd = -1;
        let mut slave: RawFd = -1;
        let mut ws = libc::winsize {
            ws_row: rows,
            ws_col: cols,
            ws_xpixel: xpixel,
            ws_ypixel: ypixel,
        };
        let rc = unsafe {
            libc::openpty(
                &mut master,
                &mut slave,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut ws,
            )
        };
        assert_eq!(rc, 0, "openpty failed: {}", std::io::Error::last_os_error());
        Self { master, slave }
    }
}

impl Drop for PtyPair {
    fn drop(&mut self) {
        unsafe {
            if self.master >= 0 {
                libc::close(self.master);
            }
            if self.slave >= 0 {
                libc::close(self.slave);
            }
        }
    }
}

struct FakeTermGuard {
    stop: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl Drop for FakeTermGuard {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn write_all_raw(fd: RawFd, mut data: &[u8]) {
    while !data.is_empty() {
        let n = unsafe { libc::write(fd, data.as_ptr().cast::<libc::c_void>(), data.len()) };
        if n < 0 {
            let err = std::io::Error::last_os_error();
            if err.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            if err.kind() == std::io::ErrorKind::WouldBlock {
                std::thread::sleep(Duration::from_millis(1));
                continue;
            }
            break;
        }
        data = &data[n as usize..];
    }
}

fn read_available(fd: RawFd, buf: &mut [u8], timeout_ms: i32) -> usize {
    let mut pfd = libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    };
    let rc = unsafe { libc::poll(&mut pfd, 1, timeout_ms) };
    if rc <= 0 || (pfd.revents & libc::POLLIN) == 0 {
        return 0;
    }
    let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast::<libc::c_void>(), buf.len()) };
    n.max(0) as usize
}

#[derive(Clone, Copy)]
struct FakeTermProfile {
    cell_reply: &'static str,
    xtversion: &'static str,
    allow_shm: bool,
    allow_file: bool,
    allow_inline: bool,
    kitty_keyboard: bool,
    mouse_pixels: bool,
    inject_on_graphics_ok: &'static [u8],
}

fn spawn_fake_terminal(
    master_fd: RawFd,
    profile: FakeTermProfile,
) -> (FakeTermGuard, Arc<Mutex<Vec<u8>>>) {
    let stop = Arc::new(AtomicBool::new(false));
    let transcript = Arc::new(Mutex::new(Vec::<u8>::new()));

    let stop_c = Arc::clone(&stop);
    let transcript_c = Arc::clone(&transcript);

    let handle = std::thread::spawn(move || {
        let mut scan_buf = Vec::<u8>::new();
        let mut chunk = [0u8; 4096];
        let mut injected = false;

        while !stop_c.load(Ordering::Relaxed) {
            let n = read_available(master_fd, &mut chunk, 15);
            if n == 0 {
                continue;
            }
            {
                let mut tr = transcript_c.lock().unwrap();
                tr.extend_from_slice(&chunk[..n]);
            }
            scan_buf.extend_from_slice(&chunk[..n]);

            loop {
                // Consume and respond in wire order based on earliest recognized escape sequence.
                let mut candidates: Vec<(usize, usize, &'static str)> = Vec::new();
                for (tag, pat) in [
                    ("16t", b"\x1b[16t".as_slice()),
                    ("14t", b"\x1b[14t".as_slice()),
                    ("xtver", b"\x1b[>0q".as_slice()),
                    ("kitty_kb", b"\x1b[?u".as_slice()),
                    ("mpx", b"\x1b[?1016$p".as_slice()),
                    ("da1", b"\x1b[c".as_slice()),
                ] {
                    if let Some(pos) = scan_buf.windows(pat.len()).position(|w| w == pat) {
                        candidates.push((pos, pos + pat.len(), tag));
                    }
                }
                if let Some(apc_start) = scan_buf.windows(3).position(|w| w == b"\x1b_G")
                    && let Some(end_rel) = scan_buf[apc_start + 3..].windows(2).position(|w| w == b"\x1b\\")
                {
                    candidates.push((apc_start, apc_start + 3 + end_rel + 2, "apc"));
                }

                let Some((start, end, kind)) = candidates.into_iter().min_by_key(|c| c.0) else {
                    break;
                };

                let seq = scan_buf[start..end].to_vec();
                scan_buf.drain(..end);

                match kind {
                    "16t" => write_all_raw(master_fd, profile.cell_reply.as_bytes()),
                    "14t" => write_all_raw(master_fd, b"\x1b[4;600;800t"),
                    "xtver" => write_all_raw(master_fd, profile.xtversion.as_bytes()),
                    "kitty_kb" => {
                        if profile.kitty_keyboard {
                            write_all_raw(master_fd, b"\x1b[?1u");
                        }
                    }
                    "mpx" => {
                        let code = if profile.mouse_pixels { '1' } else { '0' };
                        let rep = format!("\x1b[?1016;{code}$y");
                        write_all_raw(master_fd, rep.as_bytes());
                    }
                    "da1" => write_all_raw(master_fd, b"\x1b[?62;22c"),
                    "apc" => {
                        let text = String::from_utf8_lossy(&seq);
                        let body = text
                            .strip_prefix("\x1b_G")
                            .and_then(|s| s.strip_suffix("\x1b\\"))
                            .unwrap_or("");
                        let (meta, _payload) = body.split_once(';').unwrap_or((body, ""));
                        if meta.contains("a=q") {
                            let id = meta
                                .split(',')
                                .find_map(|kv| kv.strip_prefix("i="))
                                .unwrap_or("1");
                            let is_shm = meta.contains("t=s");
                            let is_file = meta.contains("t=f");
                            let ok = if is_shm {
                                profile.allow_shm
                            } else if is_file {
                                profile.allow_file
                            } else {
                                profile.allow_inline
                            };
                            let status = if ok { "OK" } else { "ERROR:unsupported" };
                            let mut rep = format!("\x1b_Gi={id};{status}\x1b\\").into_bytes();
                            if ok && !injected && !profile.inject_on_graphics_ok.is_empty() {
                                injected = true;
                                rep.extend_from_slice(profile.inject_on_graphics_ok);
                            }
                            write_all_raw(master_fd, &rep);
                        }
                    }
                    _ => {}
                }
            }
            if scan_buf.len() > 32768 {
                let excess = scan_buf.len() - 4096;
                scan_buf.drain(..excess);
            }
        }
    });

    (
        FakeTermGuard {
            stop,
            handle: Some(handle),
        },
        transcript,
    )
}

fn wait_for_cond(timeout: Duration, mut pred: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if pred() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    false
}

#[test]
fn pty_probing_ghostty_kitty_and_inline_fallback() {
    let _env_guard =
        EnvGuard::clear(&["TERM_PROGRAM", "TERM_PROGRAM_VERSION", "TMUX", "SUNAMI_FRAMES"]);

    // 1. Ghostty with t=s SHM, CSI 16t, XTVERSION, Kitty KB, 1016 pixel mouse, + interleaved "xyz".
    {
        let pty = PtyPair::open(80, 30, 80 * 16, 30 * 34);
        let (_term_guard, transcript) = spawn_fake_terminal(
            pty.master,
            FakeTermProfile {
                cell_reply: "\x1b[6;34;16t",
                xtversion: "\x1bP>|ghostty 1.3.1\x1b\\",
                allow_shm: true,
                allow_file: true,
                allow_inline: true,
                kitty_keyboard: true,
                mouse_pixels: true,
                inject_on_graphics_ok: b"xyz",
            },
        );
        let (guard, metrics, caps, pending) =
            TerminalGuard::enter_with_fds(pty.slave, pty.slave, false).unwrap();
        assert_eq!(metrics.cell_w, 16);
        assert_eq!(metrics.cell_h, 34);
        assert_eq!(metrics.xpixel, 80 * 16);
        assert_eq!(metrics.ypixel, 30 * 34);
        assert_eq!(caps.identity, TerminalIdentity::Ghostty { version: (1, 3, 1) });
        assert_eq!(caps.transport, GraphicsTransport::Shared);
        assert!(caps.kitty_keyboard);
        assert!(caps.mouse_pixels);
        assert_eq!(pending, b"xyz");

        drop(guard);
        assert!(wait_for_cond(Duration::from_secs(2), || {
            let text = String::from_utf8_lossy(&transcript.lock().unwrap()).into_owned();
            text.contains("\x1b[?1049l")
                && text.contains("\x1b[?25h")
                && text.contains("\x1b[<u")
                && text.contains("\x1b]9;4;0\x1b\\")
                && text.contains("a=d,d=A")
        }));
        drop(_term_guard);
    }

    // 2. Kitty 0.48.1 -> transient_images() enabled.
    {
        let pty = PtyPair::open(80, 24, 800, 480);
        let (_term_guard, _) = spawn_fake_terminal(
            pty.master,
            FakeTermProfile {
                cell_reply: "\x1b[6;20;10t",
                xtversion: "\x1bP>|kitty(0.48.1)\x1b\\",
                allow_shm: true,
                allow_file: true,
                allow_inline: true,
                kitty_keyboard: true,
                mouse_pixels: true,
                inject_on_graphics_ok: b"",
            },
        );
        let (guard, _metrics, caps, pending) =
            TerminalGuard::enter_with_fds(pty.slave, pty.slave, false).unwrap();
        assert_eq!(caps.identity, TerminalIdentity::Kitty { version: (0, 48, 1) });
        assert!(caps.identity.transient_images());
        assert_eq!(caps.transport, GraphicsTransport::Shared);
        assert!(pending.is_empty());
        drop(guard);
        drop(_term_guard);
    }

    // 3. WezTerm / Inline fallback (t=s/t=f refused, t=d accepted, no Kitty KB, no 1016 pixel mouse).
    {
        let pty = PtyPair::open(80, 24, 800, 480);
        let (_term_guard, transcript) = spawn_fake_terminal(
            pty.master,
            FakeTermProfile {
                cell_reply: "\x1b[6;20;10t",
                xtversion: "\x1bP>|WezTerm 20240203\x1b\\",
                allow_shm: false,
                allow_file: false,
                allow_inline: true,
                kitty_keyboard: false,
                mouse_pixels: false,
                inject_on_graphics_ok: b"",
            },
        );
        let (guard, _metrics, caps, _) =
            TerminalGuard::enter_with_fds(pty.slave, pty.slave, false).unwrap();
        assert_eq!(caps.identity, TerminalIdentity::WezTerm);
        assert_eq!(caps.transport, GraphicsTransport::Inline);
        assert!(!caps.kitty_keyboard);
        assert!(!caps.mouse_pixels);

        drop(guard);
        assert!(wait_for_cond(Duration::from_secs(2), || {
            let text = String::from_utf8_lossy(&transcript.lock().unwrap()).into_owned();
            text.contains("\x1b[>4;0m") && text.contains("\x1b[?1049l") && text.contains("\x1b[?25h")
                && !text.contains("\x1b]9;4;")
        }));
        drop(_term_guard);
    }
}
