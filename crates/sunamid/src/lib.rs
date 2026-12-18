pub mod ipc_engine;
pub mod server;
pub mod ssh;

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use sunami_core::engine::MockEngineAdapter;
    use sunami_proto::{
        ClientRequest, DaemonEvent, PROTOCOL_VERSION, StorageContext, read_frame, write_frame,
    };
    use tempfile::tempdir;
    use tokio::io::BufReader;
    use tokio::net::UnixStream;
    use tokio::sync::mpsc;

    use crate::ipc_engine::ShmTracker;
    use crate::server::{DaemonPaths, run_daemon_server};

    #[tokio::test]
    async fn daemon_socket_serves_multi_client_attach_open_command_status_and_stop() {
        let tmp = tempdir().unwrap();
        let sock_path = tmp.path().join("sunamid.sock");
        let lock_path = tmp.path().join("sunamid.lock");
        let data_dir = tmp.path().join("data");
        let cfg_dir = tmp.path().join("config");

        let mock = Arc::new(MockEngineAdapter::new());
        let (_eng_tx, eng_rx) = mpsc::unbounded_channel();
        let tracker = Arc::new(ShmTracker::default());

        let paths = DaemonPaths {
            socket_path: sock_path.clone(),
            lock_path,
            data_dir,
            config_dir: cfg_dir,
        };

        let server_task = tokio::spawn(run_daemon_server(paths, mock.clone(), eng_rx, tracker, None));

        // Wait briefly for socket creation.
        for _ in 0..50 {
            if sock_path.exists() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert!(sock_path.exists());

        // Client 1: interactive Window attach.
        let s1 = UnixStream::connect(&sock_path).await.unwrap();
        let (r1, mut w1) = s1.into_split();
        let mut br1 = BufReader::new(r1);
        let mut scratch = String::new();

        write_frame(
            &mut w1,
            &ClientRequest::Hello {
                protocol_version: PROTOCOL_VERSION,
            },
        )
        .await
        .unwrap();
        let hello_ack: DaemonEvent = read_frame(&mut br1, &mut scratch).await.unwrap().unwrap();
        assert!(matches!(hello_ack, DaemonEvent::HelloAck { .. }));

        write_frame(
            &mut w1,
            &ClientRequest::AttachWindow {
                cols: 100,
                rows: 40,
                cell_w: 10,
                cell_h: 20,
                dpr: 2.0,
                initial_urls: vec!["https://example.com".to_string()],
                context: StorageContext::Profile {
                    name: "default".to_string(),
                },
                ssh_host: None,
                supports_patches: false,
            },
        )
        .await
        .unwrap();
        let attached: DaemonEvent = read_frame(&mut br1, &mut scratch).await.unwrap().unwrap();
        assert!(matches!(attached, DaemonEvent::WindowAttached { .. }));

        // Client 2: CLI open + status + stop.
        let s2 = UnixStream::connect(&sock_path).await.unwrap();
        let (r2, mut w2) = s2.into_split();
        let mut br2 = BufReader::new(r2);
        let mut scratch2 = String::new();

        write_frame(
            &mut w2,
            &ClientRequest::OpenUrls {
                urls: vec!["https://example.org".to_string()],
                context: StorageContext::Profile {
                    name: "default".to_string(),
                },
                background: true,
            },
        )
        .await
        .unwrap();
        let open_res: DaemonEvent = read_frame(&mut br2, &mut scratch2).await.unwrap().unwrap();
        assert!(matches!(
            open_res,
            DaemonEvent::CommandResult { ok: true, .. }
        ));

        write_frame(&mut w2, &ClientRequest::DaemonStatus)
            .await
            .unwrap();
        let status_res: DaemonEvent = read_frame(&mut br2, &mut scratch2).await.unwrap().unwrap();
        match status_res {
            DaemonEvent::DaemonStatusResult {
                buffers, windows, ..
            } => {
                assert_eq!(buffers, 2);
                assert_eq!(windows, 1);
            }
            other => panic!("unexpected status: {other:?}"),
        }

        write_frame(&mut w2, &ClientRequest::DaemonStop)
            .await
            .unwrap();
        let stop_res: DaemonEvent = read_frame(&mut br2, &mut scratch2).await.unwrap().unwrap();
        assert!(matches!(
            stop_res,
            DaemonEvent::CommandResult { ok: true, .. }
        ));

        server_task.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn daemon_socket_lists_buffers_headlessly_without_waking_them() {
        use sunami_proto::{BufferId, BufferLifecycle};

        let tmp = tempdir().unwrap();
        let sock_path = tmp.path().join("sunamid.sock");
        let lock_path = tmp.path().join("sunamid.lock");
        let data_dir = tmp.path().join("data");
        let cfg_dir = tmp.path().join("config");

        let mock = Arc::new(MockEngineAdapter::new());
        let (_eng_tx, eng_rx) = mpsc::unbounded_channel();
        let tracker = Arc::new(ShmTracker::default());
        let paths = DaemonPaths {
            socket_path: sock_path.clone(),
            lock_path,
            data_dir,
            config_dir: cfg_dir,
        };
        let server_task = tokio::spawn(run_daemon_server(paths, mock, eng_rx, tracker, None));

        for _ in 0..50 {
            if sock_path.exists() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert!(sock_path.exists());

        let s = UnixStream::connect(&sock_path).await.unwrap();
        let (r, mut w) = s.into_split();
        let mut br = BufReader::new(r);
        let mut scratch = String::new();

        write_frame(
            &mut w,
            &ClientRequest::Hello {
                protocol_version: PROTOCOL_VERSION,
            },
        )
        .await
        .unwrap();
        let ack: DaemonEvent = read_frame(&mut br, &mut scratch).await.unwrap().unwrap();
        assert!(matches!(ack, DaemonEvent::HelloAck { .. }));

        // Headless open in background with zero attached windows.
        write_frame(
            &mut w,
            &ClientRequest::OpenUrls {
                urls: vec![
                    "https://first.example".to_string(),
                    "https://second.example".to_string(),
                ],
                context: StorageContext::Profile {
                    name: "default".to_string(),
                },
                background: true,
            },
        )
        .await
        .unwrap();
        let open_res: DaemonEvent = read_frame(&mut br, &mut scratch).await.unwrap().unwrap();
        assert!(matches!(open_res, DaemonEvent::CommandResult { ok: true, .. }));

        write_frame(&mut w, &ClientRequest::ListBuffers).await.unwrap();
        let list_res: DaemonEvent = read_frame(&mut br, &mut scratch).await.unwrap().unwrap();
        match list_res {
            DaemonEvent::BufferList { buffers } => {
                assert_eq!(buffers.len(), 2);
                assert_eq!(buffers[0].id, BufferId(1));
                assert_eq!(buffers[0].url, "https://first.example");
                assert_eq!(buffers[0].lifecycle, BufferLifecycle::Unloaded);
                assert_eq!(buffers[1].id, BufferId(2));
                assert_eq!(buffers[1].url, "https://second.example");
                assert_eq!(buffers[1].lifecycle, BufferLifecycle::Unloaded);
            }
            other => panic!("unexpected list_buffers reply: {other:?}"),
        }

        // Confirm ListBuffers neither attached a window nor woke any runtime.
        write_frame(&mut w, &ClientRequest::DaemonStatus).await.unwrap();
        let status_res: DaemonEvent = read_frame(&mut br, &mut scratch).await.unwrap().unwrap();
        match status_res {
            DaemonEvent::DaemonStatusResult {
                buffers,
                live_runtimes,
                windows,
                ..
            } => {
                assert_eq!(buffers, 2);
                assert_eq!(live_runtimes, 0);
                assert_eq!(windows, 0);
            }
            other => panic!("unexpected status: {other:?}"),
        }

        write_frame(&mut w, &ClientRequest::DaemonStop).await.unwrap();
        let stop_res: DaemonEvent = read_frame(&mut br, &mut scratch).await.unwrap().unwrap();
        assert!(matches!(stop_res, DaemonEvent::CommandResult { ok: true, .. }));

        server_task.await.unwrap().unwrap();
    }
}
