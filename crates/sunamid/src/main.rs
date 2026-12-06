use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Result;
use clap::Parser;
use sunamid::ipc_engine::{ElectronEngineAdapter, ShmTracker, locate_engine_dir};
use sunamid::server::{DaemonPaths, run_daemon_server};
use tokio::sync::mpsc;

#[derive(Debug, Parser)]
#[command(name = "sunamid", about = "Sunami persistent background browser daemon")]
struct Args {
    #[arg(long)]
    socket: Option<PathBuf>,
    #[arg(long)]
    data_dir: Option<PathBuf>,
    #[arg(long)]
    config_dir: Option<PathBuf>,
    #[arg(long)]
    disable_gpu_osr: bool,
}

fn default_paths(args: &Args) -> DaemonPaths {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    let runtime_dir = std::env::var_os("XDG_RUNTIME_DIR")
        .map(|d| PathBuf::from(d).join("sunami"))
        .unwrap_or_else(|| home.join("Library/Caches/sunami"));
    let socket_path = args
        .socket
        .clone()
        .unwrap_or_else(|| runtime_dir.join("sunamid.sock"));
    let lock_path = socket_path.with_extension("lock");
    let data_dir = args.data_dir.clone().unwrap_or_else(|| {
        std::env::var_os("SUNAMI_DATA_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join("Library/Application Support/sunami"))
    });
    let config_dir = args
        .config_dir
        .clone()
        .unwrap_or_else(|| home.join(".config/sunami"));
    DaemonPaths {
        socket_path,
        lock_path,
        data_dir,
        config_dir,
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "sunamid=info".into()),
        )
        .init();

    let args = Args::parse();
    let paths = default_paths(&args);
    let engine_dir = locate_engine_dir()?;
    let (eng_tx, eng_rx) = mpsc::unbounded_channel();
    let shm_tracker = Arc::new(ShmTracker::default());
    let electron = ElectronEngineAdapter::spawn(
        engine_dir,
        args.disable_gpu_osr,
        eng_tx,
        Arc::clone(&shm_tracker),
    )
    .await?;

    run_daemon_server(
        paths,
        Arc::clone(&electron),
        eng_rx,
        shm_tracker,
        Some(electron),
    )
    .await
}
