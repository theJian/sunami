use std::collections::HashMap;
use std::os::fd::{FromRawFd, RawFd};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde::Serialize;

use crate::vt::{
    DumpArtifactsResult, MouseReq, PixelSample, PlacementInfo, ScreenSnapshot, VtProfile,
    VtTerminal, write_all_fd,
};

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProcessStatus {
    pub alive: bool,
    pub exit_code: Option<i32>,
    pub signal: Option<i32>,
}

struct PtyPair {
    master: RawFd,
    slave: RawFd,
}

impl PtyPair {
    fn open(cols: u16, rows: u16, cell_w: u16, cell_h: u16) -> Result<Self> {
        let mut master: RawFd = -1;
        let mut slave: RawFd = -1;
        let mut ws = libc::winsize {
            ws_row: rows.max(1),
            ws_col: cols.max(1),
            ws_xpixel: cols.max(1).saturating_mul(cell_w.max(1)),
            ws_ypixel: rows.max(1).saturating_mul(cell_h.max(1)),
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
        if rc != 0 {
            return Err(std::io::Error::last_os_error()).context("openpty failed");
        }
        Ok(Self { master, slave })
    }

    fn set_size(&self, cols: u16, rows: u16, cell_w: u16, cell_h: u16) -> Result<()> {
        let ws = libc::winsize {
            ws_row: rows.max(1),
            ws_col: cols.max(1),
            ws_xpixel: cols.max(1).saturating_mul(cell_w.max(1)),
            ws_ypixel: rows.max(1).saturating_mul(cell_h.max(1)),
        };
        let rc = unsafe { libc::ioctl(self.master, libc::TIOCSWINSZ, &ws) };
        if rc != 0 {
            return Err(std::io::Error::last_os_error()).context("TIOCSWINSZ failed");
        }
        Ok(())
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

#[derive(Debug, Clone, Default)]
struct ExitState {
    exited: bool,
    exit_code: Option<i32>,
    signal: Option<i32>,
}

pub struct PtySession {
    pty: PtyPair,
    vt: Arc<Mutex<VtTerminal>>,
    child: Mutex<Child>,
    exit_state: Arc<Mutex<ExitState>>,
    stop: Arc<AtomicBool>,
    reader_handle: Option<std::thread::JoinHandle<()>>,
    cols: u16,
    rows: u16,
    cell_w: u16,
    cell_h: u16,
}

impl PtySession {
    #[allow(clippy::too_many_arguments)]
    pub fn spawn(
        argv: &[String],
        cols: u16,
        rows: u16,
        cell_w: u16,
        cell_h: u16,
        cwd: Option<&str>,
        env: &HashMap<String, String>,
        env_remove: &[String],
        profile: VtProfile,
    ) -> Result<Self> {
        if argv.is_empty() {
            bail!("spawn requires non-empty argv");
        }
        let cols = cols.max(1);
        let rows = rows.max(1);
        let cell_w = cell_w.max(1);
        let cell_h = cell_h.max(1);

        let pty = PtyPair::open(cols, rows, cell_w, cell_h)?;
        let vt = Arc::new(Mutex::new(VtTerminal::new(
            cols,
            rows,
            cell_w,
            cell_h,
            Some(pty.master),
            profile,
        )?));

        let slave_in = unsafe { libc::dup(pty.slave) };
        let slave_out = unsafe { libc::dup(pty.slave) };
        let slave_err = unsafe { libc::dup(pty.slave) };
        if slave_in < 0 || slave_out < 0 || slave_err < 0 {
            for fd in [slave_in, slave_out, slave_err] {
                if fd >= 0 {
                    unsafe { libc::close(fd) };
                }
            }
            return Err(std::io::Error::last_os_error()).context("dup slave fd failed");
        }

        let mut cmd = Command::new(&argv[0]);
        cmd.args(&argv[1..]);
        if let Some(dir) = cwd {
            cmd.current_dir(dir);
        }
        for k in env_remove {
            cmd.env_remove(k);
        }
        cmd.env("TERM", "xterm-256color");
        for (k, v) in env {
            cmd.env(k, v);
        }
        cmd.stdin(Stdio::from(unsafe { std::fs::File::from_raw_fd(slave_in) }))
            .stdout(Stdio::from(unsafe { std::fs::File::from_raw_fd(slave_out) }))
            .stderr(Stdio::from(unsafe { std::fs::File::from_raw_fd(slave_err) }));

        let master_fd = pty.master;
        let slave_fd = pty.slave;
        unsafe {
            cmd.pre_exec(move || {
                if libc::setsid() < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                if libc::ioctl(slave_fd, libc::TIOCSCTTY as _, 0) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                if master_fd > 2 {
                    let _ = libc::close(master_fd);
                }
                if slave_fd > 2 {
                    let _ = libc::close(slave_fd);
                }
                Ok(())
            });
        }

        let child = cmd
            .spawn()
            .with_context(|| format!("failed to spawn {}", argv[0]))?;

        // Close slave in parent so master receives EOF as soon as child exits.
        unsafe {
            libc::close(pty.slave);
        }
        let mut pty = pty;
        pty.slave = -1;

        let stop = Arc::new(AtomicBool::new(false));
        let exit_state = Arc::new(Mutex::new(ExitState::default()));
        let vt_c = Arc::clone(&vt);
        let stop_c = Arc::clone(&stop);

        let reader_handle = std::thread::Builder::new()
            .name("vt-pty-reader".to_string())
            .spawn(move || {
                let mut chunk = [0u8; 65536];
                while !stop_c.load(Ordering::Relaxed) {
                    let mut pfd = libc::pollfd {
                        fd: master_fd,
                        events: libc::POLLIN,
                        revents: 0,
                    };
                    let rc = unsafe { libc::poll(&mut pfd, 1, 20) };
                    if rc < 0 {
                        let err = std::io::Error::last_os_error();
                        if err.kind() == std::io::ErrorKind::Interrupted {
                            continue;
                        }
                        break;
                    }
                    if rc == 0 {
                        continue;
                    }
                    if (pfd.revents & libc::POLLIN) != 0 {
                        let n = unsafe {
                            libc::read(master_fd, chunk.as_mut_ptr().cast(), chunk.len())
                        };
                        if n > 0 {
                            vt_c.lock().unwrap().feed(&chunk[..n as usize]);
                        } else if n == 0 {
                            break;
                        } else {
                            let err = std::io::Error::last_os_error();
                            if err.kind() != std::io::ErrorKind::Interrupted
                                && err.kind() != std::io::ErrorKind::WouldBlock
                            {
                                break;
                            }
                        }
                    } else if (pfd.revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL)) != 0 {
                        break;
                    }
                }
            })?;

        Ok(Self {
            pty,
            vt,
            child: Mutex::new(child),
            exit_state,
            stop,
            reader_handle: Some(reader_handle),
            cols,
            rows,
            cell_w,
            cell_h,
        })
    }

    pub fn pid(&self) -> u32 {
        self.child.lock().unwrap().id()
    }

    pub fn press(&self, key: &str) -> Result<()> {
        let bytes = self.vt.lock().unwrap().encode_key(key)?;
        if !bytes.is_empty() {
            write_all_fd(self.pty.master, &bytes);
        }
        Ok(())
    }

    pub fn type_text(&self, text: &str) -> Result<()> {
        let bytes = self.vt.lock().unwrap().encode_text_keys(text)?;
        if !bytes.is_empty() {
            write_all_fd(self.pty.master, &bytes);
        }
        Ok(())
    }

    pub fn paste(&self, text: &str) -> Result<()> {
        let bytes = self.vt.lock().unwrap().encode_paste(text)?;
        if !bytes.is_empty() {
            write_all_fd(self.pty.master, &bytes);
        }
        Ok(())
    }

    pub fn mouse(&self, req: &MouseReq) -> Result<()> {
        let bytes = self.vt.lock().unwrap().encode_mouse(req)?;
        if !bytes.is_empty() {
            write_all_fd(self.pty.master, &bytes);
        }
        Ok(())
    }

    pub fn resize(
        &mut self,
        cols: u16,
        rows: u16,
        cell_w: Option<u16>,
        cell_h: Option<u16>,
    ) -> Result<()> {
        self.cols = cols.max(1);
        self.rows = rows.max(1);
        if let Some(cw) = cell_w {
            self.cell_w = cw.max(1);
        }
        if let Some(ch) = cell_h {
            self.cell_h = ch.max(1);
        }
        self.pty.set_size(self.cols, self.rows, self.cell_w, self.cell_h)?;
        self.vt
            .lock()
            .unwrap()
            .resize(self.cols, self.rows, self.cell_w, self.cell_h)?;
        let pid = self.pid() as libc::pid_t;
        unsafe {
            libc::kill(-pid, libc::SIGWINCH);
            libc::kill(pid, libc::SIGWINCH);
        }
        Ok(())
    }

    pub fn screen(&self) -> ScreenSnapshot {
        self.vt.lock().unwrap().screen()
    }

    pub fn placements(&self) -> Vec<PlacementInfo> {
        self.vt.lock().unwrap().placements()
    }

    pub fn pixel_at(&self, x_px: u32, y_px: u32) -> Option<PixelSample> {
        self.vt.lock().unwrap().pixel_at(x_px, y_px)
    }

    pub fn dump_artifacts(&self, dir: &Path) -> Result<DumpArtifactsResult> {
        self.vt.lock().unwrap().dump_artifacts(dir)
    }

    pub fn osc52(&self) -> Vec<String> {
        self.vt.lock().unwrap().osc52_copies()
    }

    pub fn send_signal(&self, sig: &str) -> Result<()> {
        let signum = match sig.trim().to_ascii_uppercase().as_str() {
            "SIGINT" | "INT" => libc::SIGINT,
            "SIGTERM" | "TERM" => libc::SIGTERM,
            "SIGHUP" | "HUP" => libc::SIGHUP,
            "SIGSTOP" | "STOP" => libc::SIGSTOP,
            "SIGCONT" | "CONT" => libc::SIGCONT,
            other => bail!("unsupported signal '{other}'"),
        };
        if !self.status()?.alive {
            return Ok(());
        }
        let pid = self.pid() as libc::pid_t;
        let rc = unsafe {
            let pg_rc = libc::kill(-pid, signum);
            if pg_rc != 0 {
                libc::kill(pid, signum)
            } else {
                0
            }
        };
        if rc != 0 {
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() != Some(libc::ESRCH) {
                return Err(err).context("kill failed");
            }
        }
        Ok(())
    }

    pub fn status(&self) -> Result<ProcessStatus> {
        let mut exit_guard = self.exit_state.lock().unwrap();
        if !exit_guard.exited {
            let mut child = self.child.lock().unwrap();
            if let Some(status) = child.try_wait()? {
                use std::os::unix::process::ExitStatusExt;
                exit_guard.exited = true;
                exit_guard.exit_code = status.code();
                exit_guard.signal = status.signal();
            }
        }
        Ok(ProcessStatus {
            alive: !exit_guard.exited,
            exit_code: exit_guard.exit_code,
            signal: exit_guard.signal,
        })
    }

    pub fn close(&mut self, timeout_ms: u64) -> Result<ProcessStatus> {
        let deadline = Instant::now() + Duration::from_millis(timeout_ms);
        let mut st = self.status()?;
        if st.alive {
            let pid = self.pid() as libc::pid_t;
            unsafe {
                libc::kill(pid, libc::SIGTERM);
            }
            while Instant::now() < deadline {
                st = self.status()?;
                if !st.alive {
                    break;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            if st.alive {
                let _ = self.child.lock().unwrap().kill();
                let status = self.child.lock().unwrap().wait()?;
                use std::os::unix::process::ExitStatusExt;
                let mut exit_guard = self.exit_state.lock().unwrap();
                exit_guard.exited = true;
                exit_guard.exit_code = status.code();
                exit_guard.signal = status.signal();
                st = ProcessStatus {
                    alive: false,
                    exit_code: exit_guard.exit_code,
                    signal: exit_guard.signal,
                };
            }
        }
        self.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.reader_handle.take() {
            let _ = handle.join();
        }
        Ok(st)
    }
}

impl Drop for PtySession {
    fn drop(&mut self) {
        let _ = self.close(500);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signal_delivers_sigint_and_captures_cleanup_output() {
        let mut session = PtySession::spawn(
            &[
                "/bin/sh".to_string(),
                "-c".to_string(),
                "trap 'printf cleanup_done; exit 0' INT; printf ready; sleep 10".to_string(),
            ],
            80,
            25,
            10,
            20,
            None,
            &HashMap::new(),
            &[],
            VtProfile::default(),
        )
        .unwrap();

        let ready_deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < ready_deadline {
            if session.screen().text.contains("ready") {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(session.screen().text.contains("ready"));

        session.send_signal("SIGINT").unwrap();

        let exit_deadline = Instant::now() + Duration::from_secs(3);
        let mut status = session.status().unwrap();
        while status.alive && Instant::now() < exit_deadline {
            std::thread::sleep(Duration::from_millis(20));
            status = session.status().unwrap();
        }
        assert!(!status.alive);
        assert_eq!(status.exit_code, Some(0));

        let text_deadline = Instant::now() + Duration::from_secs(1);
        while Instant::now() < text_deadline {
            if session.screen().text.contains("cleanup_done") {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            session.screen().text.contains("cleanup_done"),
            "screen text after SIGINT: {:?}",
            session.screen().text
        );
        let _ = session.close(500);
    }
}
