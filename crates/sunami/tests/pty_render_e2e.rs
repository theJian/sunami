use std::ffi::CString;
use std::io::{BufRead, BufReader, Write};
use std::os::fd::{FromRawFd, RawFd};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use sunami::terminal::{GraphicsTransport, TerminalGuard, TerminalIdentity};

struct TestTempDir(PathBuf);

impl TestTempDir {
    fn new() -> Self {
        let p = std::env::temp_dir().join(format!(
            "sunami-pty-e2e-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&p).unwrap();
        Self(p)
    }

    fn path(&self) -> &std::path::Path {
        &self.0
    }
}

impl Drop for TestTempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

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

struct ChildGuard(Option<Child>);

impl ChildGuard {
    fn new(child: Child) -> Self {
        Self(Some(child))
    }

    fn take(&mut self) -> Option<Child> {
        self.0.take()
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            unsafe {
                libc::kill(child.id() as libc::pid_t, libc::SIGTERM);
            }
            let deadline = Instant::now() + Duration::from_millis(1500);
            let exited = loop {
                if let Ok(Some(_)) = child.try_wait() {
                    break true;
                }
                if Instant::now() >= deadline {
                    break false;
                }
                std::thread::sleep(Duration::from_millis(20));
            };
            if !exited {
                let _ = child.kill();
                let _ = child.wait();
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

#[derive(Debug, Clone)]
struct CapturedFrame {
    img_w: u32,
    img_h: u32,
    crop_h: u32,
    rgba: Vec<u8>,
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

fn read_and_unlink_shm_for_test(shm_name: &str, expected_len: usize) -> Option<Vec<u8>> {
    let c_name = CString::new(shm_name).ok()?;
    let fd = unsafe { libc::shm_open(c_name.as_ptr(), libc::O_RDONLY, 0) };
    if fd < 0 {
        return None;
    }
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstat(fd, &mut st) } != 0 {
        unsafe {
            libc::close(fd);
            libc::shm_unlink(c_name.as_ptr());
        }
        return None;
    }
    let len = usize::try_from(st.st_size).unwrap_or(0).min(expected_len);
    let mut out = None;
    if len > 0 {
        let ptr = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                len,
                libc::PROT_READ,
                libc::MAP_SHARED,
                fd,
                0,
            )
        };
        if ptr != libc::MAP_FAILED {
            let mut v = vec![0u8; len];
            unsafe {
                std::ptr::copy_nonoverlapping(ptr.cast::<u8>(), v.as_mut_ptr(), len);
                libc::munmap(ptr, len);
            }
            out = Some(v);
        }
    }
    unsafe {
        libc::close(fd);
        libc::shm_unlink(c_name.as_ptr());
    }
    out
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
) -> (
    FakeTermGuard,
    Arc<Mutex<Vec<u8>>>,
    Arc<Mutex<Vec<CapturedFrame>>>,
) {
    let stop = Arc::new(AtomicBool::new(false));
    let transcript = Arc::new(Mutex::new(Vec::<u8>::new()));
    let frames = Arc::new(Mutex::new(Vec::<CapturedFrame>::new()));

    let stop_c = Arc::clone(&stop);
    let transcript_c = Arc::clone(&transcript);
    let frames_c = Arc::clone(&frames);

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
                    "da1" => {
                        write_all_raw(master_fd, b"\x1b[?62;22c");
                    }
                    "apc" => {
                        let text = String::from_utf8_lossy(&seq);
                        let body = text
                            .strip_prefix("\x1b_G")
                            .and_then(|s| s.strip_suffix("\x1b\\"))
                            .unwrap_or("");
                        let (meta, payload) = body.split_once(';').unwrap_or((body, ""));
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
                        } else if meta.contains("a=T") && meta.contains("t=s") && !payload.is_empty() {
                            let parse_u32 = |key: &str| -> u32 {
                                meta.split(',')
                                    .find_map(|kv| kv.strip_prefix(key))
                                    .and_then(|v| v.parse().ok())
                                    .unwrap_or(0)
                            };
                            let img_w = parse_u32("s=");
                            let img_h = parse_u32("v=");
                            let crop_h = parse_u32("h=");
                            if let Ok(name_bytes) = STANDARD.decode(payload)
                                && let Ok(shm_name) = std::str::from_utf8(&name_bytes)
                                && let Some(rgba) = read_and_unlink_shm_for_test(
                                    shm_name,
                                    (img_w as usize).saturating_mul(img_h as usize).saturating_mul(4),
                                )
                            {
                                frames_c.lock().unwrap().push(CapturedFrame {
                                    img_w,
                                    img_h,
                                    crop_h,
                                    rgba,
                                });
                            }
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
        frames,
    )
}

fn locate_sunamid_bin() -> PathBuf {
    let cur = std::env::current_exe().expect("current_exe");
    let target_dir = cur.parent().and_then(|p| p.parent()).expect("target_dir");
    let candidate = target_dir.join("sunamid");
    if candidate.exists() {
        return candidate;
    }
    let sunami_bin = PathBuf::from(env!("CARGO_BIN_EXE_sunami"));
    let sibling = sunami_bin.parent().unwrap().join("sunamid");
    assert!(
        sibling.exists(),
        "expected sunamid binary at {} or {}",
        candidate.display(),
        sibling.display()
    );
    sibling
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
    let _env_guard = EnvGuard::clear(&["TERM_PROGRAM", "TERM_PROGRAM_VERSION", "TMUX", "SUNAMI_FRAMES"]);

    // 1. Ghostty with t=s SHM, CSI 16t, XTVERSION, Kitty KB, 1016 pixel mouse, + interleaved "xyz".
    {
        let pty = PtyPair::open(80, 30, 80 * 16, 30 * 34);
        let (_term_guard, transcript, _) = spawn_fake_terminal(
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
                && text.contains("a=d,d=A")
        }));
        drop(_term_guard);
    }

    // 2. Kitty 0.48.1 -> transient_images() enabled.
    {
        let pty = PtyPair::open(80, 24, 800, 480);
        let (_term_guard, _tr, _) = spawn_fake_terminal(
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
        let (_term_guard, transcript, _) = spawn_fake_terminal(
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
        }));
        drop(_term_guard);
    }
}

#[test]
fn pty_live_electron_rendering_and_nyxt_ux_e2e() {
    let tmp = TestTempDir::new();
    let sock_path = tmp.path().join("sunamid.sock");
    let data_dir = tmp.path().join("data");
    let cfg_dir = tmp.path().join("config");
    std::fs::create_dir_all(&data_dir).unwrap();
    std::fs::create_dir_all(&cfg_dir).unwrap();

    // Start isolated sunamid daemon + live Electron OSR worker.
    let sunamid_bin = locate_sunamid_bin();
    let engine_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../engine");
    let log_path = tmp.path().join("sunamid.log");
    let log_file = std::fs::File::create(&log_path).unwrap();
    let err_file = log_file.try_clone().unwrap();

    let mut daemon_cmd = Command::new(&sunamid_bin);
    daemon_cmd
        .arg("--socket")
        .arg(&sock_path)
        .arg("--data-dir")
        .arg(&data_dir)
        .arg("--config-dir")
        .arg(&cfg_dir)
        .env("SUNAMI_ENGINE_DIR", &engine_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::from(log_file))
        .stderr(Stdio::from(err_file));
    let mut daemon_guard = ChildGuard::new(daemon_cmd.spawn().expect("spawn sunamid"));

    assert!(
        wait_for_cond(Duration::from_secs(12), || UnixStream::connect(&sock_path).is_ok()),
        "sunamid failed to bind socket {}; log:\n{}",
        sock_path.display(),
        std::fs::read_to_string(&log_path).unwrap_or_default()
    );

    let pty = PtyPair::open(80, 25, 800, 500);
    let (_term_guard, transcript, frames) = spawn_fake_terminal(
        pty.master,
        FakeTermProfile {
            cell_reply: "\x1b[6;20;10t",
            xtversion: "\x1bP>|ghostty 1.3.1\x1b\\",
            allow_shm: true,
            allow_file: true,
            allow_inline: true,
            kitty_keyboard: true,
            mouse_pixels: true,
            inject_on_graphics_ok: b"",
        },
    );

    let html_url = "data:text/html,<body style=\"margin:0;background:%23e6321e\"><a href=\"https://example.com\">Link</a></body>";
    let sunami_bin = PathBuf::from(env!("CARGO_BIN_EXE_sunami"));

    let spawn_client = |pty: &PtyPair, html_url: &str| {
        let slave_in = unsafe { libc::dup(pty.slave) };
        let slave_out = unsafe { libc::dup(pty.slave) };
        let slave_err = unsafe { libc::dup(pty.slave) };
        assert!(slave_in >= 0 && slave_out >= 0 && slave_err >= 0);

        let slave_for_tty = pty.slave;
        let mut client_cmd = Command::new(&sunami_bin);
        if !html_url.is_empty() { client_cmd.arg(html_url); }
        client_cmd
            .arg("--socket")
            .arg(&sock_path)
            .env_remove("TERM_PROGRAM")
            .env_remove("TERM_PROGRAM_VERSION")
            .env_remove("TMUX")
            .env_remove("SUNAMI_FRAMES")
            .stdin(Stdio::from(unsafe { std::fs::File::from_raw_fd(slave_in) }))
            .stdout(Stdio::from(unsafe { std::fs::File::from_raw_fd(slave_out) }))
            .stderr(Stdio::from(unsafe { std::fs::File::from_raw_fd(slave_err) }));
        unsafe {
            client_cmd.pre_exec(move || {
                if libc::setsid() < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                if libc::ioctl(slave_for_tty, libc::TIOCSCTTY as _, 0) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                if slave_for_tty > 2 {
                    let _ = libc::close(slave_for_tty);
                }
                Ok(())
            });
        }
        ChildGuard::new(client_cmd.spawn().expect("spawn sunami"))
    };
    let mut client_guard = spawn_client(&pty, html_url);

    let transcript_len = || transcript.lock().unwrap().len();
    let transcript_since = |offset: usize| -> String {
        let tr = transcript.lock().unwrap();
        let slice = if offset <= tr.len() { &tr[offset..] } else { &[] };
        String::from_utf8_lossy(slice).into_owned()
    };

    // 1. Verify live Chromium OSR -> IOSurface/SHM -> Kitty APC emits #e6321e at exact 800x480!
    let got_red_frame = wait_for_cond(Duration::from_secs(15), || {
        let fs = frames.lock().unwrap();
        fs.iter().any(|f| {
            if f.img_w != 800 || f.img_h != 480 {
                return false;
            }
            let cx = f.img_w as usize / 2;
            let cy = f.img_h as usize / 2;
            let idx = (cy * f.img_w as usize + cx) * 4;
            if idx + 3 >= f.rgba.len() {
                return false;
            }
            let (r, g, b, a) = (f.rgba[idx], f.rgba[idx + 1], f.rgba[idx + 2], f.rgba[idx + 3]);
            r > 200 && g < 80 && b < 60 && a == 255
        })
    });
    assert!(
        got_red_frame,
        "expected 800x480 live Chromium frame with #e6321e center pixel; captured={:?}\nsunamid log:\n{}",
        frames
            .lock()
            .unwrap()
            .iter()
            .map(|f| (f.img_w, f.img_h, f.crop_h, f.rgba.get(0..4).map(|s| s.to_vec())))
            .collect::<Vec<_>>(),
        std::fs::read_to_string(&log_path).unwrap_or_default()
    );

    // 2. Press 'o' -> Open Nyxt Prompt Buffer -> cropped placement (0 < h < 480) + Prompt UI.
    let mark_prompt = transcript_len();
    write_all_raw(pty.master, b"o");
    assert!(
        wait_for_cond(Duration::from_secs(5), || {
            let out = transcript_since(mark_prompt);
            if !out.contains("Open URL") {
                return false;
            }
            out.split("w=800,h=").skip(1).any(|rest| {
                rest.split(',').next()
                    .and_then(|num| num.parse::<u32>().ok())
                    .is_some_and(|h| h > 0 && h < 480)
            })
        }),
        "expected cropped Kitty placement (0 < h < 480) and Open URL prompt, got: {}",
        transcript_since(mark_prompt)
    );

    // 3. Press Esc via Kitty CSI 27u -> closes Prompt Buffer and restores full 480px placement.
    let mark_esc = transcript_len();
    write_all_raw(pty.master, b"\x1b[27u");
    assert!(
        wait_for_cond(Duration::from_secs(5), || {
            let out = transcript_since(mark_esc);
            out.contains("a=p,x=0,y=0,w=800,h=480") || out.contains("w=800,h=480")
        }),
        "expected restored 800x480 placement after Esc, got: {}",
        transcript_since(mark_esc)
    );

    // 4. Press 'g' then 't' -> opens Nyxt History Tree internal buffer, deletes image (d=I).
    let mark_hist = transcript_len();
    write_all_raw(pty.master, b"gt");
    assert!(
        wait_for_cond(Duration::from_secs(5), || {
            let out = transcript_since(mark_hist);
            out.contains("a=d,d=I") && out.contains("History Tree")
        }),
        "expected image deletion + History Tree TUI, got: {}\nsunamid log:\n{}",
        transcript_since(mark_hist),
        std::fs::read_to_string(&log_path).unwrap_or_default()
    );

    // 5. Press 'q' -> closes History Tree internal buffer back to WebBuffer.
    let mark_back = transcript_len();
    write_all_raw(pty.master, b"q");
    assert!(
        wait_for_cond(Duration::from_secs(5), || {
            let out = transcript_since(mark_back);
            !out.contains("History Tree") && (out.contains("NORMAL") && out.contains("a=T,"))
        }),
        "expected return to WebBuffer with fresh a=T render, got: {}\nsunamid log:\n{}",
        transcript_since(mark_back),
        std::fs::read_to_string(&log_path).unwrap_or_default()
    );

    let second = PtyPair::open(80, 25, 800, 500);
    let (_second_guard, second_output, second_frames) = spawn_fake_terminal(
        second.master,
        FakeTermProfile {
            cell_reply: "\x1b[6;20;10t",
            xtversion: "\x1bP>|ghostty 1.3.1\x1b\\",
            allow_shm: true,
            allow_file: true,
            allow_inline: true,
            kitty_keyboard: true,
            mouse_pixels: true,
            inject_on_graphics_ok: b"",
        },
    );

    let mut second_client = spawn_client(&second, "");
    assert!(wait_for_cond(Duration::from_secs(8), || !second_frames.lock().unwrap().is_empty()),
        "a second terminal must receive a full frame of the existing page");
    let mut status_socket = UnixStream::connect(&sock_path).unwrap();
    writeln!(status_socket, "{}", serde_json::json!({"type":"daemon_status"})).unwrap();
    let mut line = String::new();
    BufReader::new(status_socket).read_line(&mut line).unwrap();
    let status: serde_json::Value = serde_json::from_str(&line).unwrap();
    let worker = status["engine_pid"].as_u64().unwrap() as i32;
    assert!(worker > 1);
    let before = transcript_len();
    let first_count = frames.lock().unwrap().len();
    let second_count = second_frames.lock().unwrap().len();
    assert_eq!(unsafe { libc::kill(worker, libc::SIGTERM) }, 0);
    assert!(wait_for_cond(Duration::from_secs(8), || transcript_since(before).contains("Engine restored")));
    let same_pixels = || {
        let first = frames.lock().unwrap();
        let other = second_frames.lock().unwrap();
        first[first_count..].iter().any(|a| a.img_w == 800 && a.img_h == 480 &&
            other[second_count..].iter().any(|b| a.img_w == b.img_w && a.img_h == b.img_h && a.rgba == b.rgba))
    };
    assert!(wait_for_cond(Duration::from_secs(8), same_pixels), "viewers must receive identical pixels");
    write_all_raw(second.master, b"ZZ");
    let mut child = second_client.take().unwrap();
    let exited = wait_for_cond(Duration::from_secs(4), || child.try_wait().unwrap().is_some());
    if !exited {
        child.kill().unwrap();
        child.wait().unwrap();
    }
    assert!(exited, "ZZ must exit the invoking terminal");
    assert!(child.wait().unwrap().success());
    assert!(wait_for_cond(Duration::from_secs(2), || {
        String::from_utf8_lossy(&second_output.lock().unwrap()).contains("\x1b[?1049l")
    }));

    // 6. Press C-w v -> vertical split pane with divider '│' and second placement.
    let mark_split = transcript_len();
    write_all_raw(pty.master, b"\x17v");
    assert!(
        wait_for_cond(Duration::from_secs(5), || {
            let out = transcript_since(mark_split);
            out.contains("│") && (out.contains("p=2") || out.contains("a=p,") || out.contains("a=T,"))
        }),
        "expected vertical split divider and placement, got: {}\nsunamid log:\n{}",
        transcript_since(mark_split),
        std::fs::read_to_string(&log_path).unwrap_or_default()
    );

    // 7. Press 'ZQ' -> quits daemon and client cleanly restoring terminal.
    write_all_raw(pty.master, b"ZQ");
    let mut client = client_guard.take().unwrap();
    let deadline = Instant::now() + Duration::from_secs(6);
    let exited = loop {
        if let Some(status) = client.try_wait().unwrap() {
            break Some(status);
        }
        if Instant::now() >= deadline {
            let _ = client.kill();
            let _ = client.wait();
            break None;
        }
        std::thread::sleep(Duration::from_millis(25));
    };
    let status = exited.expect("sunami should exit promptly on ZQ");
    assert!(status.success(), "sunami exited with {status}");

    assert!(
        wait_for_cond(Duration::from_secs(3), || {
            let text = String::from_utf8_lossy(&transcript.lock().unwrap()).into_owned();
            text.contains("\x1b[?1049l") && text.contains("\x1b[?25h") && text.contains("\x1b[<u")
        }),
        "expected clean terminal restore sequence on exit"
    );

    if let Some(mut d) = daemon_guard.take() {
        let _ = d.wait();
    }
    drop(_term_guard);
    let _ = std::io::stdout().flush();
}
