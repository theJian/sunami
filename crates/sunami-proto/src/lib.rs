pub mod client;
pub mod codec;
pub mod engine;
pub mod types;

pub use client::*;
pub use codec::{CodecError, MAX_FRAME_BYTES, read_frame, write_frame};
pub use engine::*;
pub use types::*;

#[cfg(test)]
mod tests {
    use tokio::io::{BufReader, duplex};

    use super::*;

    #[test]
    fn inspector_theme_wire_identity() {
        for dark in [true, false] {
            let fixture = serde_json::json!({
                "type": "set_devtools_theme", "req_id": 9, "buffer_id": 30, "runtime_gen": 2, "dark": dark
            });
            let request: EngineRequest = serde_json::from_value(fixture.clone()).unwrap();
            assert_eq!(serde_json::to_value(request).unwrap(), fixture);
        }
    }

    #[test]
    fn native_inspector_wire_identity() {
        let fixture = serde_json::json!({
            "type": "create_devtools", "req_id": 4, "buffer_id": 30, "runtime_gen": 2,
            "target_id": 5, "target_gen": 1, "gpu_osr": true, "max_fps": 60,
            "viewport": { "width_px": 800, "height_px": 600, "dpr": 2.0 }
        });
        let request: EngineRequest = serde_json::from_value(fixture.clone()).unwrap();
        assert_eq!(serde_json::to_value(request).unwrap(), fixture);
    }

    #[test]
    fn storage_context_partitions_and_privacy() {
        let profile = StorageContext::Profile {
            name: "work.dev".to_string(),
        };
        assert_eq!(profile.partition_name(), "persist:profile_work~2edev");
        assert!(!profile.is_private());
        assert!(!profile.is_ephemeral());

        let private = StorageContext::Private {
            id: "abc-123".to_string(),
        };
        assert_eq!(private.partition_name(), "private_abc-123");
        assert!(private.is_private());
        assert!(private.is_ephemeral());

        let ssh = StorageContext::Ssh {
            host: "prod@10.0.0.1".to_string(),
            session_id: "s1".to_string(),
        };
        assert_eq!(ssh.partition_name(), "ssh_prod~4010~2e0~2e0~2e1.s1");
        assert!(!ssh.is_private());
        assert!(ssh.is_ephemeral());
    }

    #[test]
    fn partition_names_distinguish_utf8_case_escapes_and_ssh_components() {
        let profile = |name: &str| StorageContext::Profile { name: name.into() }.partition_name();
        assert_eq!(profile("work-dev-1"), "persist:profile_work-dev-1");
        assert_eq!(profile("work_one"), "persist:profile_work~5fone");
        assert_ne!(profile("work.one"), "persist:profile_work_one");
        let names = ["work.one", "work_one", "work~2eone", "Work_one", "工作", "个人"];
        let partitions: std::collections::HashSet<_> =
            names.map(|name| profile(name).to_ascii_lowercase()).into();
        assert_eq!(partitions.len(), names.len());

        let ssh = |host: &str, session: &str| StorageContext::Ssh {
            host: host.into(),
            session_id: session.into(),
        }.partition_name();
        assert_ne!(ssh("host_a", "b"), ssh("host", "a_b"));
    }

    #[tokio::test]
    async fn ndjson_codec_round_trip() {
        let (mut client_w, client_r) = duplex(4096);
        let mut reader = BufReader::new(client_r);

        let req = ClientRequest::KeyInput(KeyEvent {
            code: KeyCode::Char('f'),
            modifiers: Modifiers {
                shift: false,
                ctrl: true,
                alt: false,
                meta: false,
            },
            kind: KeyEventKind::Press,
            text: None,
        });
        write_frame(&mut client_w, &req).await.unwrap();

        let evt = EngineEvent::NavigationCommitted {
            buffer_id: BufferId(42),
            runtime_gen: RuntimeGen(7),
            url: "https://example.com".to_string(),
            is_in_page: false,
        };
        write_frame(&mut client_w, &evt).await.unwrap();
        drop(client_w);

        let mut scratch = String::new();
        let decoded_req: ClientRequest = read_frame(&mut reader, &mut scratch).await.unwrap().unwrap();
        match decoded_req {
            ClientRequest::KeyInput(k) => {
                assert_eq!(k.code, KeyCode::Char('f'));
                assert!(k.modifiers.ctrl);
            }
            other => panic!("unexpected req: {other:?}"),
        }

        let decoded_evt: EngineEvent = read_frame(&mut reader, &mut scratch).await.unwrap().unwrap();
        match decoded_evt {
            EngineEvent::NavigationCommitted {
                buffer_id,
                runtime_gen,
                url,
                is_in_page,
            } => {
                assert_eq!(buffer_id, BufferId(42));
                assert_eq!(runtime_gen, RuntimeGen(7));
                assert_eq!(url, "https://example.com");
                assert!(!is_in_page);
            }
            other => panic!("unexpected evt: {other:?}"),
        }

        let eof: Option<ClientRequest> = read_frame(&mut reader, &mut scratch).await.unwrap();
        assert!(eof.is_none());
    }

    #[tokio::test]
    async fn tagged_mouse_and_input_variants_serialize_cleanly() {
        let mouse = MouseEvent {
            kind: MouseEventKind::Down,
            button: MouseButton::Left,
            x_px: 120,
            y_px: 240,
            modifiers: Modifiers::none(),
            delta_x: 0,
            delta_y: 0,
        };
        let client_msg = ClientRequest::MouseInput(mouse);
        let client_json = serde_json::to_string(&client_msg).unwrap();
        let client_back: ClientRequest = serde_json::from_str(&client_json).unwrap();
        assert!(matches!(client_back, ClientRequest::MouseInput(_)));

        let engine_req = EngineRequest::SendInput {
            buffer_id: BufferId(1),
            runtime_gen: RuntimeGen(2),
            input: EngineInputEvent::Mouse { mouse },
        };
        let engine_json = serde_json::to_string(&engine_req).unwrap();
        let mut wire = Vec::new();
        write_frame(&mut wire, &client_msg).await.unwrap();
        write_frame(&mut wire, &engine_req).await.unwrap();
        assert_eq!(wire, format!("{client_json}\n{engine_json}\n").as_bytes());

        let engine_back: EngineRequest = serde_json::from_str(&engine_json).unwrap();
        assert!(matches!(
            engine_back,
            EngineRequest::SendInput {
                input: EngineInputEvent::Mouse { .. },
                ..
            }
        ));
    }

    #[test]
    fn internal_buffer_snapshot_round_trips_over_json() {
        let ev = DaemonEvent::RenderState(WindowRenderSnapshot {
            window_id: WindowId(1),
            cols: 80,
            rows: 25,
            focused_pane: PaneId(1),
            panes: vec![PaneRenderSnapshot {
                pane_id: PaneId(1),
                focused: true,
                cell_rect: CellRect {
                    col: 0,
                    row: 0,
                    cols: 80,
                    rows: 24,
                },
                visible_rows: 24,
                crop_height_px: 480,
                full_pixel_rect: PixelRect {
                    x: 0,
                    y: 0,
                    width: 800,
                    height: 480,
                },
                content: PaneContentSnapshot::Internal(InternalBufferRenderSnapshot {
                    kind: InternalBufferKind::HistoryTree,
                    title: "*History-Tree*".to_string(),
                    scroll_offset: 0,
                    selected_line: 1,
                    lines: vec!["History Tree for Buffer #1".to_string()],
                }),
            }],
            borders: vec![],
            prompt: None,
            status_bar: StatusBarSnapshot {
                input_mode: InputMode::Normal,
                context_badge: "default".to_string(),
                loading: false,
                progress_pct: 100,
                title: "*History-Tree*".to_string(),
                url: String::new(),
                active_modes: vec![],
                mouse_enabled: false,
                ssh_disconnected: false,
                buffer_index: 0,
                buffer_count: 1,
                echo_message: None,
            },
        });

        let json = serde_json::to_string(&ev).unwrap();
        let back: DaemonEvent = serde_json::from_str(&json).unwrap();
        match back {
            DaemonEvent::RenderState(snap) => match &snap.panes[0].content {
                PaneContentSnapshot::Internal(internal) => {
                    assert_eq!(internal.kind, InternalBufferKind::HistoryTree);
                    assert_eq!(internal.lines, vec!["History Tree for Buffer #1"]);
                }
                other => panic!("expected Internal pane snapshot, got {other:?}"),
            },
            other => panic!("expected RenderState, got {other:?}"),
        }
    }

    #[test]
    fn engine_request_list_devtools_targets_serializes_expected_type_tag() {
        let val = serde_json::to_value(EngineRequest::ListDevToolsTargets { req_id: 2 }).unwrap();
        assert_eq!(
            val.get("type").and_then(|v| v.as_str()),
            Some("list_devtools_targets")
        );
        assert_eq!(val.get("req_id").and_then(|v| v.as_u64()), Some(2));
    }

    #[test]
    fn list_buffers_request_and_response_round_trip_over_json() {
        let req_val = serde_json::to_value(ClientRequest::ListBuffers).unwrap();
        assert_eq!(
            req_val.get("type").and_then(|v| v.as_str()),
            Some("list_buffers")
        );
        let req_back: ClientRequest = serde_json::from_value(req_val).unwrap();
        assert!(matches!(req_back, ClientRequest::ListBuffers));

        let summary = BufferSummary {
            id: BufferId(3),
            url: "https://example.com/".to_string(),
            title: "Example".to_string(),
            context: StorageContext::Profile {
                name: "default".to_string(),
            },
            lifecycle: BufferLifecycle::Unloaded,
            modes: vec!["blocker-mode".to_string()],
            is_pinned: true,
            is_devtools: false,
        };
        let ev = DaemonEvent::BufferList {
            buffers: vec![summary.clone()],
        };
        let ev_val = serde_json::to_value(&ev).unwrap();
        assert_eq!(
            ev_val.get("type").and_then(|v| v.as_str()),
            Some("buffer_list")
        );
        let ev_json = serde_json::to_string(&ev).unwrap();
        let ev_back: DaemonEvent = serde_json::from_str(&ev_json).unwrap();
        match ev_back {
            DaemonEvent::BufferList { buffers } => assert_eq!(buffers, vec![summary]),
            other => panic!("expected BufferList, got {other:?}"),
        }
    }
}
