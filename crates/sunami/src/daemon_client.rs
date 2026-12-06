use std::fs::{self, OpenOptions};
use std::os::unix::io::AsRawFd;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use anyhow::{Context, Result};
use sunami_proto::{ClientRequest, DaemonEvent, PROTOCOL_VERSION, read_frame, write_frame};
use tokio::io::{BufReader, ReadHalf, WriteHalf};
use tokio::net::UnixStream;

pub fn default_socket_path() -> PathBuf {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    let runtime_dir = std::env::var_os("XDG_RUNTIME_DIR")
        .map(|d| PathBuf::from(d).join("sunami"))
        .unwrap_or_else(|| home.join("Library/Caches/sunami"));
    runtime_dir.join("sunamid.sock")
}

pub struct DaemonRpcConn {
    pub reader: BufReader<ReadHalf<UnixStream>>,
    pub writer: WriteHalf<UnixStream>,
    pub scratch: String,
}

impl DaemonRpcConn {
    pub async fn connect_existing(socket_path: &Path) -> Result<Self> {
        let stream = UnixStream::connect(socket_path)
            .await
            .with_context(|| format!("failed to connect to {}", socket_path.display()))?;
        Self::handshake(stream).await
    }

    pub async fn connect_or_autostart(
        socket_path: &Path,
        disable_gpu_osr: bool,
    ) -> Result<Self> {
        if let Ok(conn) = Self::connect_existing(socket_path).await {
            return Ok(conn);
        }

        if let Some(dir) = socket_path.parent() {
            fs::create_dir_all(dir)?;
        }
        let lock_path = socket_path.with_extension("autostart.lock");
        let lock_file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&lock_path)?;
        unsafe {
            libc::flock(lock_file.as_raw_fd(), libc::LOCK_EX);
        }

        // Another client might have finished launching `sunamid` while waiting on lock.
        if let Ok(conn) = Self::connect_existing(socket_path).await {
            return Ok(conn);
        }

        spawn_sunamid_detached(socket_path, disable_gpu_osr)?;

        let mut wait_ms = 25u64;
        let deadline = tokio::time::Instant::now() + Duration::from_millis(5000);
        loop {
            if let Ok(conn) = Self::connect_existing(socket_path).await {
                return Ok(conn);
            }
            if tokio::time::Instant::now() >= deadline {
                anyhow::bail!("timed out waiting for sunamid at {}", socket_path.display());
            }
            tokio::time::sleep(Duration::from_millis(wait_ms)).await;
            wait_ms = (wait_ms * 2).min(200);
        }
    }

    async fn handshake(stream: UnixStream) -> Result<Self> {
        let (r, mut w) = tokio::io::split(stream);
        let mut reader = BufReader::new(r);
        write_frame(
            &mut w,
            &ClientRequest::Hello {
                protocol_version: PROTOCOL_VERSION,
            },
        )
        .await?;
        let mut scratch = String::new();
        match read_frame::<_, DaemonEvent>(&mut reader, &mut scratch).await? {
            Some(DaemonEvent::HelloAck {
                protocol_version, ..
            }) if protocol_version == PROTOCOL_VERSION => Ok(Self {
                reader,
                writer: w,
                scratch,
            }),
            Some(DaemonEvent::Error { message }) => anyhow::bail!("{message}"),
            other => anyhow::bail!("unexpected handshake reply from sunamid: {other:?}"),
        }
    }

    pub async fn send(&mut self, req: &ClientRequest) -> Result<()> {
        write_frame(&mut self.writer, req).await?;
        Ok(())
    }

    pub async fn recv(&mut self) -> Result<Option<DaemonEvent>> {
        Ok(read_frame(&mut self.reader, &mut self.scratch).await?)
    }
}

fn spawn_sunamid_detached(socket_path: &Path, disable_gpu_osr: bool) -> Result<()> {
    let bin = locate_sunamid_bin()?;
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    let log_dir = home.join("Library/Logs/sunami");
    fs::create_dir_all(&log_dir)?;
    let log_file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(log_dir.join("sunamid.log"))?;
    let err_file = log_file.try_clone()?;

    let mut cmd = Command::new(bin);
    cmd.arg("--socket").arg(socket_path);
    if disable_gpu_osr {
        cmd.arg("--disable-gpu-osr");
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::from(log_file))
        .stderr(Stdio::from(err_file));

    unsafe {
        cmd.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    cmd.spawn().context("failed to spawn sunamid")?;
    Ok(())
}

fn locate_sunamid_bin() -> Result<PathBuf> {
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        let sibling = dir.join("sunamid");
        if sibling.exists() {
            return Ok(sibling);
        }
    }
    Ok(PathBuf::from("sunamid"))
}
