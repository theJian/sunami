use std::collections::HashMap;
use std::net::TcpListener;
use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context, Result};
use sunami_proto::{ProxyConfig, ProxyMode};
use tokio::net::TcpStream;
use tokio::process::{Child, Command};
use tokio::sync::mpsc;

#[derive(Debug)]
pub struct SshTunnelEntry {
    pub host: String,
    pub port: u16,
    pub partition: String,
    pub child: Child,
}

/// Manages `ssh -N -D 127.0.0.1:<port> <host>` SOCKS5 tunnels for `sunami --ssh`.
#[derive(Debug, Default)]
pub struct SshTunnelManager {
    tunnels: HashMap<String, SshTunnelEntry>,
}

impl SshTunnelManager {
    pub fn count(&self) -> usize {
        self.tunnels.len()
    }

    pub fn proxy_config_for_port(port: u16) -> ProxyConfig {
        ProxyConfig {
            mode: ProxyMode::FixedServers,
            proxy_rules: format!("socks5://127.0.0.1:{port}"),
            // Critical: allow remote localhost services to resolve through the SSH tunnel.
            proxy_bypass_rules: "<-loopback>".to_string(),
        }
    }

    pub async fn ensure_tunnel(
        &mut self,
        host: &str,
        partition: &str,
        disconnect_tx: mpsc::UnboundedSender<String>,
    ) -> Result<ProxyConfig> {
        if let Some(entry) = self.tunnels.get_mut(partition) {
            if entry.child.try_wait()?.is_none() {
                return Ok(Self::proxy_config_for_port(entry.port));
            }
            self.tunnels.remove(partition);
        }

        let port = allocate_loopback_port()?;
        let mut child = Command::new("ssh")
            .args([
                "-N",
                "-o",
                "ExitOnForwardFailure=yes",
                "-o",
                "ServerAliveInterval=15",
                "-o",
                "ServerAliveCountMax=3",
                "-D",
                &format!("127.0.0.1:{port}"),
                host,
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .with_context(|| format!("failed to spawn ssh tunnel for {host}"))?;

        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(status) = child.try_wait()? {
                anyhow::bail!("ssh tunnel to {host} exited early with {status}");
            }
            if TcpStream::connect(("127.0.0.1", port)).await.is_ok() {
                break;
            }
            if tokio::time::Instant::now() >= deadline {
                let _ = child.kill().await;
                anyhow::bail!("timed out waiting for SSH SOCKS5 tunnel on 127.0.0.1:{port}");
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }

        let pid = child.id();
        let part_owned = partition.to_string();
        if let Some(pid) = pid {
            tokio::spawn(async move {
                loop {
                    tokio::time::sleep(Duration::from_secs(2)).await;
                    let alive = unsafe { libc::kill(pid as libc::pid_t, 0) } == 0;
                    if !alive {
                        let _ = disconnect_tx.send(part_owned);
                        break;
                    }
                }
            });
        }

        self.tunnels.insert(
            partition.to_string(),
            SshTunnelEntry {
                host: host.to_string(),
                port,
                partition: partition.to_string(),
                child,
            },
        );
        Ok(Self::proxy_config_for_port(port))
    }

    pub async fn close_partition(&mut self, partition: &str) {
        if let Some(mut entry) = self.tunnels.remove(partition) {
            let _ = entry.child.kill().await;
        }
    }

    pub async fn shutdown_all(&mut self) {
        for (_, mut entry) in self.tunnels.drain() {
            let _ = entry.child.kill().await;
        }
    }
}

fn allocate_loopback_port() -> Result<u16> {
    let listener = TcpListener::bind(("127.0.0.1", 0))?;
    Ok(listener.local_addr()?.port())
}
