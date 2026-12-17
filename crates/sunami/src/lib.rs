pub mod daemon_client;
pub mod input_parser;
pub mod kitty_gfx;
mod progress;
pub mod renderer;
pub mod terminal;

#[cfg(test)]
mod tests {
    use std::io::Read;

    use base64::{Engine as _, engine::general_purpose::STANDARD};
    use flate2::read::ZlibDecoder;
    use sunami_proto::{
        BufferId, BufferLifecycle, CellRect, InputMode, KeyCode, KeyEventKind, MouseButton,
        MouseEventKind, PaneContentSnapshot, PaneId, PaneRenderSnapshot, PixelRect,
        PromptCandidateSnapshot, PromptRenderSnapshot, StatusBarSnapshot, WindowId,
        WindowRenderSnapshot,
    };

    use crate::input_parser::{InputParser, ParsedTerminalInput};
    use crate::kitty_gfx::{
        KittyTransmitter, PlacementRect, encode_shm_transmit_and_place,
    };
    use crate::renderer::TuiRenderer;
    use crate::terminal::{
        GraphicsTransport, TerminalCapabilities, TerminalIdentity, Wrapper, contradicts_cell,
        find_xtversion, parse_kitty_probe_reply,
    };

    #[test]
    fn input_parser_handles_kitty_keys_cjk_paste_and_sgr_pixels_mouse() {
        let mut parser = InputParser::new();

        // Kitty press `Ctrl+Shift+Esc` (`CSI 27;6:1u` where modifiers 1 + 1(shift) + 4(ctrl) = 6).
        let evs = parser.feed(b"\x1b[27;6:1u");
        assert_eq!(evs.len(), 1);
        match &evs[0] {
            ParsedTerminalInput::Key(k) => {
                assert_eq!(k.code, KeyCode::Escape);
                assert!(k.modifiers.ctrl && k.modifiers.shift);
                assert_eq!(k.kind, KeyEventKind::Press);
            }
            other => panic!("unexpected: {other:?}"),
        }

        // Kitty release `j` (`CSI 106;1:3u`).
        let rel = parser.feed(b"\x1b[106;1:3u");
        match &rel[0] {
            ParsedTerminalInput::Key(k) => {
                assert_eq!(k.code, KeyCode::Char('j'));
                assert_eq!(k.kind, KeyEventKind::Release);
            }
            other => panic!("unexpected: {other:?}"),
        }

        // CJK IME committed text.
        let cjk = parser.feed("你好世界".as_bytes());
        assert_eq!(cjk, vec![ParsedTerminalInput::Text("你好世界".to_string())]);

        // Bracketed paste across split reads.
        assert!(parser.feed(b"\x1b[200~hello ").is_empty());
        let pasted = parser.feed(b"world\x1b[201~");
        assert_eq!(
            pasted,
            vec![ParsedTerminalInput::Paste("hello world".to_string())]
        );

        // SGR-Pixels mouse press (`CSI <0;320;180M`) converts 1-based -> 0-based (319, 179).
        let mouse_down = parser.feed(b"\x1b[<0;320;180M");
        match &mouse_down[0] {
            ParsedTerminalInput::Mouse(m) => {
                assert_eq!(m.kind, MouseEventKind::Down);
                assert_eq!(m.button, MouseButton::Left);
                assert_eq!(m.x_px, 319);
                assert_eq!(m.y_px, 179);
            }
            other => panic!("unexpected: {other:?}"),
        }

        // Coalesced printable ASCII reads emit individual Key events rather than one Text chunk.
        let chord = parser.feed(b"gt");
        assert_eq!(chord.len(), 2);
        match (&chord[0], &chord[1]) {
            (ParsedTerminalInput::Key(k1), ParsedTerminalInput::Key(k2)) => {
                assert_eq!(k1.code, KeyCode::Char('g'));
                assert!(!k1.modifiers.shift);
                assert_eq!(k2.code, KeyCode::Char('t'));
                assert!(!k2.modifiers.shift);
            }
            other => panic!("unexpected chord events: {other:?}"),
        }

        // Non-ASCII UTF-8 followed by printable ASCII emits Text then Key.
        let mixed = parser.feed("你好a".as_bytes());
        assert_eq!(mixed.len(), 2);
        assert_eq!(mixed[0], ParsedTerminalInput::Text("你好".to_string()));
        match &mixed[1] {
            ParsedTerminalInput::Key(k) => {
                assert_eq!(k.code, KeyCode::Char('a'));
                assert!(!k.modifiers.shift);
            }
            other => panic!("unexpected mixed tail event: {other:?}"),
        }
    }

    #[test]
    fn input_parser_handles_pua_keys_apc_swallow_resize_modify_other_keys_and_cell_mouse() {
        let mut parser = InputParser::with_capabilities(false, (10, 20));

        // Stray APC/OSC/DCS sequences are consumed silently with zero phantom keys.
        assert!(parser.feed(b"\x1b_Gi=1;OK\x1b\\\x1b]10;rgb:ff/ff/ff\x1b\\\x1bP>|ghostty 1.3.1\x1b\\").is_empty());

        // Official Kitty PUA: F1=57364, F12=57375, keypad Left=57417, bare modifier LeftShift=57441 (ignored).
        let evs = parser.feed(b"\x1b[57364u\x1b[57375u\x1b[57417u\x1b[57441u");
        assert_eq!(evs.len(), 3);
        assert!(matches!(&evs[0], ParsedTerminalInput::Key(k) if k.code == KeyCode::F(1)));
        assert!(matches!(&evs[1], ParsedTerminalInput::Key(k) if k.code == KeyCode::F(12)));
        assert!(matches!(&evs[2], ParsedTerminalInput::Key(k) if k.code == KeyCode::Left));

        // xterm modifyOtherKeys (`CSI 27;5;105~` = Ctrl+i) and CSI 48t resize + CSI 6t cell size.
        let extra = parser.feed(b"\x1b[27;5;105~\x1b[48;40;120;800;1200t\x1b[6;34;16t");
        assert_eq!(extra.len(), 3);
        assert!(matches!(
            &extra[0],
            ParsedTerminalInput::Key(k) if k.code == KeyCode::Char('i') && k.modifiers.ctrl
        ));
        assert_eq!(
            extra[1],
            ParsedTerminalInput::Resize {
                cols: 120,
                rows: 40,
                width_px: 1200,
                height_px: 800,
            }
        );
        assert_eq!(
            extra[2],
            ParsedTerminalInput::CellSize {
                cell_w: 16,
                cell_h: 34,
            }
        );

        // SGR-Cells (1006) maps col=3,row=2 via cell center (16, 34 -> x=2*16+8=40, y=1*34+17=51)
        // and clamps negative drag coordinates cleanly.
        let cell_click = parser.feed(b"\x1b[<0;3;2M\x1b[<32;-10;2M");
        assert_eq!(cell_click.len(), 2);
        match &cell_click[0] {
            ParsedTerminalInput::Mouse(m) => {
                assert_eq!(m.x_px, 40);
                assert_eq!(m.y_px, 51);
            }
            other => panic!("unexpected: {other:?}"),
        }
        match &cell_click[1] {
            ParsedTerminalInput::Mouse(m) => {
                assert_eq!(m.kind, MouseEventKind::Drag);
                assert_eq!(m.x_px, 8);
            }
            other => panic!("unexpected: {other:?}"),
        }
    }

    #[test]
    fn chromium_cursor_names_map_to_terminal_shapes() {
        let ghostty = TerminalIdentity::Ghostty { version: (1, 4, 0) };
        let kitty = TerminalIdentity::Kitty { version: (0, 48, 1) };
        for terminal in [ghostty, kitty] {
            for (cursor, shape) in [
                ("pointer", "default"), ("hand", "pointer"), ("text", "text"),
                ("col-resize", "ew-resize"), ("row-resize", "ns-resize"),
                ("nodrop", "no-drop"), ("middle-panning", "all-scroll"),
                ("custom", "default"), ("hand\x1b\\", "default"),
            ] {
                assert_eq!(terminal.pointer_shape(cursor), shape);
            }
        }
        assert_eq!(kitty.pointer_shape("nesw-resize"), "nesw-resize");
        if cfg!(target_os = "macos") {
            assert_eq!(ghostty.pointer_shape("nesw-resize"), "ns-resize");
            assert_eq!(ghostty.pointer_shape("ne-resize"), "n-resize");
            assert_eq!(ghostty.pointer_shape("sw-resize"), "s-resize");
        }
    }

    #[test]
    fn mouse_wheel_axes_modifiers_and_unsupported_buttons() {
        let mut parser = InputParser::new();
        for (code, button, dx, dy) in [
            (64, MouseButton::WheelUp, 0, 40),
            (65, MouseButton::WheelDown, 0, -40),
            (66, MouseButton::WheelLeft, 40, 0),
            (67, MouseButton::WheelRight, -40, 0),
            (68, MouseButton::WheelLeft, 40, 0),
            (69, MouseButton::WheelRight, -40, 0),
        ] {
            let events = parser.feed(format!("\x1b[<{code};8;14M").as_bytes());
            let [ParsedTerminalInput::Mouse(mouse)] = events.as_slice() else {
                panic!("unexpected mouse events: {events:?}");
            };
            assert_eq!(mouse.kind, MouseEventKind::Wheel);
            assert_eq!(mouse.button, button);
            assert_eq!((mouse.delta_x, mouse.delta_y), (dx, dy));
            assert_eq!(mouse.modifiers.shift, code & 4 != 0);
        }
        assert!(parser.feed(b"\x1b[<65;5;4m\x1b[<128;5;4M\x1b[<128;5;4m").is_empty());
        let drag = parser.feed(b"\x1b[<56;20;30M");
        assert!(matches!(&drag[..], [ParsedTerminalInput::Mouse(m)]
            if m.kind == MouseEventKind::Drag && m.modifiers.ctrl && m.modifiers.alt));
    }

    #[test]
    fn terminal_probe_parsers_and_cell_validation() {
        let (id, range) = find_xtversion(b"noise\x1bP>|kitty(0.48.1)\x1b\\tail").unwrap();
        assert_eq!(id, TerminalIdentity::Kitty { version: (0, 48, 1) });
        assert!(id.transient_images());
        assert_eq!(range, 5..24);

        let (ghost, _) = find_xtversion(b"\x1bP>|ghostty 1.3.1\x1b\\").unwrap();
        assert!(ghost.deletes_before_replace());
        assert!(!ghost.transient_images());

        assert_eq!(
            parse_kitty_probe_reply(b"ab\x1b_Gi=299;OK\x1b\\cd", b"Gi=299;"),
            Some((true, 2..15))
        );
        let tmux_ok = b"\x1b[27;3;95~Gi=299;OK\x1b[27;3;92~";
        assert_eq!(
            parse_kitty_probe_reply(tmux_ok, b"Gi=299;"),
            Some((true, 0..tmux_ok.len()))
        );
        let tmux_err = b"\x1b[95;3uGi=300;ENOENT\x1b[92;3u";
        assert_eq!(
            parse_kitty_probe_reply(tmux_err, b"Gi=300;"),
            Some((false, 0..tmux_err.len()))
        );

        assert!(contradicts_cell(Some((16, 34)), (8, 17)));
        assert!(!contradicts_cell(Some((16, 34)), (16, 34)));
    }

    #[test]
    fn kitty_gfx_encodes_native_one_to_one_scaled_ghostty_tmux_inline_and_file() {
        // 1:1 native pixel match omits c=,r=.
        let native_seq = encode_shm_transmit_and_place(
            "/sn_1a_2",
            PlacementRect {
                col: 0,
                row: 0,
                cols: 80,
                rows: 24,
                img_w: 800,
                img_h: 720,
                crop_h: 480,
                pane_w_px: 800,
                pane_vis_h_px: 480,
                img_id: 1,
                placement_id: 1,
            },
        );
        assert!(native_seq.contains("a=T,f=32,s=800,v=720,t=s,x=0,y=0,w=800,h=480,i=1,p=1,C=1,z=0,q=2;"));
        assert!(!native_seq.contains(",c="));
        assert!(native_seq.contains("L3NuXzFhXzI="));

        // Mismatched dimensions include c=,r= clamping to pane cells.
        let scaled_seq = encode_shm_transmit_and_place(
            "/sn_1a_2",
            PlacementRect {
                col: 0,
                row: 0,
                cols: 80,
                rows: 24,
                img_w: 640,
                img_h: 720,
                crop_h: 480,
                pane_w_px: 800,
                pane_vis_h_px: 480,
                img_id: 1,
                placement_id: 1,
            },
        );
        assert!(scaled_seq.contains("h=480,c=80,r=24,i=1,p=1"));

        // Ghostty deletes before replace; Kitty 0.48 adds N=1; Tmux wraps DCS.
        let mut ghost_tx = KittyTransmitter::new(TerminalCapabilities {
            identity: TerminalIdentity::Ghostty { version: (1, 3, 1) },
            transport: GraphicsTransport::Shared,
            wrapper: Wrapper::None,
            kitty_keyboard: true,
            mouse_pixels: true,
        });
        let g_rect = PlacementRect {
            col: 0,
            row: 0,
            cols: 80,
            rows: 24,
            img_w: 800,
            img_h: 480,
            crop_h: 480,
            pane_w_px: 800,
            pane_vis_h_px: 480,
            img_id: 2,
            placement_id: 3,
        };
        let replaced = ghost_tx.transmit_and_place("/sn_g", 0, g_rect, true);
        assert!(replaced.starts_with("\x1b_Ga=d,d=i,i=2,p=3,q=2\x1b\\"));

        // File transport writes valid temp file path with t=f and cleans up on Drop.
        let file_out = ghost_tx
            .transmit_file_pixels(&[255, 0, 0, 255], g_rect, false, true)
            .unwrap();
        assert!(file_out.contains("t=f,") && file_out.contains(",N=1,q=2;"));
        drop(ghost_tx);

        // Inline zlib chunked + Tmux DCS round-trip.
        let inline_tx = KittyTransmitter::new(TerminalCapabilities {
            identity: TerminalIdentity::Kitty { version: (0, 48, 1) },
            transport: GraphicsTransport::Inline,
            wrapper: Wrapper::Tmux,
            kitty_keyboard: true,
            mouse_pixels: false,
        });
        let mut pixels = Vec::with_capacity(64 * 64 * 4);
        for i in 0..(64usize * 64 * 4) {
            pixels.push((i.wrapping_mul(37) ^ (i >> 3)) as u8);
        }
        let inline_rect = PlacementRect {
            img_w: 64,
            img_h: 64,
            crop_h: 64,
            pane_w_px: 64,
            pane_vis_h_px: 64,
            ..g_rect
        };
        let inline_seq = inline_tx.transmit_inline_pixels(&pixels, inline_rect, false);
        assert!(inline_seq.contains("\x1bPtmux;\x1b\x1b_Ga=T,f=32,o=z,s=64,v=64,t=d,"));
        assert!(inline_seq.contains(",N=1,q=2,m="));

        let mut b64_all = String::new();
        for part in inline_seq.split("\x1bPtmux;").skip(1) {
            let inner = part.strip_suffix("\x1b\\").unwrap();
            let (_, payload) = inner.split_once(';').unwrap();
            let cleaned = payload.strip_suffix("\x1b\x1b\\").unwrap();
            b64_all.push_str(cleaned);
        }
        let compressed = STANDARD.decode(b64_all).unwrap();
        let mut dec = ZlibDecoder::new(compressed.as_slice());
        let mut restored = Vec::new();
        dec.read_to_end(&mut restored).unwrap();
        assert_eq!(restored, pixels);
    }

    fn base_snap(
        panes: Vec<PaneRenderSnapshot>,
        prompt: Option<PromptRenderSnapshot>,
    ) -> WindowRenderSnapshot {
        WindowRenderSnapshot {
            window_id: WindowId(1),
            cols: 80,
            rows: 41,
            focused_pane: PaneId(1),
            panes,
            borders: vec![],
            prompt,
            status_bar: StatusBarSnapshot {
                input_mode: InputMode::Normal,
                context_badge: "default".to_string(),
                loading: false,
                progress_pct: 100,
                title: "Example".to_string(),
                url: "https://example.com".to_string(),
                active_modes: vec!["blk".to_string()],
                mouse_enabled: false,
                ssh_disconnected: false,
                buffer_index: 1,
                buffer_count: 1,
                echo_message: None,
            },
        }
    }

    #[test]
    fn prompt_cursor_tracks_command_and_scrolled_url_input() {
        let mut renderer = TuiRenderer::default();
        let mut prompt = PromptRenderSnapshot {
            prompt_label: "Command".into(),
            input: String::new(),
            cursor_pos: Some(0),
            total_candidates: 0,
            filtered_candidates: 0,
            selected_index: 0,
            scroll_offset: 0,
            rows: 2,
            candidates: vec![],
        };
        let out = renderer.render(&base_snap(vec![], Some(prompt.clone())));
        assert!(out.contains("Command (0/0) > \x1b[7m \x1b[27m"));

        prompt.prompt_label = "Open URL".into();
        prompt.input = "https://example.com/路径/end".into();
        prompt.cursor_pos = Some(prompt.input.len());
        let mut snap = base_snap(vec![], Some(prompt));
        snap.cols = 27;
        let out = renderer.render(&snap);
        assert!(out.contains(" > 路径/end\x1b[7m \x1b[27m"));
        assert!(!out.contains("Tab:mark"));

        snap.prompt.as_mut().unwrap().cursor_pos = Some("https://example.com/路".len());
        let out = renderer.render(&snap);
        assert!(out.contains(" > .com/路\x1b[7m径\x1b[27m"));

        snap.cols = 80;
        snap.prompt.as_mut().unwrap().cursor_pos = None;
        let out = renderer.render(&snap);
        assert!(out.contains("Open URL https://example.com/路径/end"));
        assert!(!out.contains("\x1b[7m") && !out.contains("Tab:mark"));
    }

    #[test]
    fn renderer_outputs_sync_update_cropped_placement_prompt_and_status() {
        let mut renderer = TuiRenderer::default();
        renderer.on_frame_ready(
            BufferId(1),
            "/sn_test_1".to_string(),
            800 * 800 * 4,
            800,
            800,
            1,
        );

        let prompt = PromptRenderSnapshot {
            prompt_label: "Open URL".to_string(),
            input: "example".to_string(),
            cursor_pos: Some(7),
            total_candidates: 10,
            filtered_candidates: 1,
            selected_index: 0,
            scroll_offset: 0,
            rows: 2,
            candidates: vec![PromptCandidateSnapshot {
                id: "1".to_string(),
                primary: "Example Site".to_string(),
                secondary: "https://example.com".to_string(),
                source_label: "Bookmark".to_string(),
                marked: true,
                selected: true,
            }],
        };

        let cropped_pane = PaneRenderSnapshot {
            pane_id: PaneId(1),
            focused: true,
            cell_rect: CellRect {
                col: 0,
                row: 0,
                cols: 80,
                rows: 40,
            },
            visible_rows: 30,
            crop_height_px: 600,
            full_pixel_rect: PixelRect {
                x: 0,
                y: 0,
                width: 800,
                height: 800,
            },
            content: PaneContentSnapshot::Web {
                buffer_id: BufferId(1),
                lifecycle: BufferLifecycle::Live,
                crash_reason: None,
                has_frame: true,
            },
        };

        let out = renderer.render(&base_snap(vec![cropped_pane.clone()], Some(prompt)));
        assert!(out.starts_with("\x1b[?2026h"));
        assert!(out.ends_with("\x1b[?2026l"));
        // 1:1 native pixel match during Prompt crop omits c=,r= and uses exact h=600.
        assert!(out.contains("w=800,h=600,i=1,p=1,C=1,z=0,q=2;"));
        assert!(out.contains("Open URL (1/10) > example"));
        assert!(out.contains("* [Bookmark] Example Site"));

        // Closing prompt clears vacated prompt rows and re-places at full 800px via a=p.
        let expanded_pane = PaneRenderSnapshot {
            visible_rows: 40,
            crop_height_px: 800,
            ..cropped_pane
        };
        let after_close = renderer.render(&base_snap(vec![expanded_pane.clone()], None));
        assert!(after_close.contains("\x1b[39;1H\x1b[2K"));
        assert!(after_close.contains("a=p,x=0,y=0,w=800,h=800,i=1,p=1,C=1,z=0,q=2"));

        // Steady-state frame update emits ZERO \x1b[2K and no status bar redraw.
        renderer.on_frame_ready(
            BufferId(1),
            "/sn_test_2".to_string(),
            800 * 800 * 4,
            800,
            800,
            2,
        );
        let fast = renderer.render_frame_update(BufferId(1)).unwrap();
        assert!(!fast.contains("\x1b[2K"));
        assert!(fast.contains("L3NuX3Rlc3RfMg=="));

        // Multi-pane mirroring same buffer emits a=T once + a=p for second pane.
        let mirrored_left = PaneRenderSnapshot {
            cell_rect: CellRect {
                col: 0,
                row: 0,
                cols: 39,
                rows: 40,
            },
            full_pixel_rect: PixelRect {
                x: 0,
                y: 0,
                width: 390,
                height: 800,
            },
            ..expanded_pane
        };
        let mirrored_right = PaneRenderSnapshot {
            pane_id: PaneId(2),
            focused: false,
            cell_rect: CellRect {
                col: 40,
                row: 0,
                cols: 40,
                rows: 40,
            },
            visible_rows: 40,
            crop_height_px: 800,
            full_pixel_rect: PixelRect {
                x: 400,
                y: 0,
                width: 400,
                height: 800,
            },
            content: PaneContentSnapshot::Web {
                buffer_id: BufferId(1),
                lifecycle: BufferLifecycle::Live,
                crash_reason: None,
                has_frame: true,
            },
        };
        renderer.on_frame_ready(
            BufferId(1),
            "/sn_test_3".to_string(),
            390 * 800 * 4,
            390,
            800,
            3,
        );
        let mirror_out = renderer.render(&base_snap(vec![mirrored_left, mirrored_right], None));
        assert_eq!(mirror_out.matches("a=T,").count(), 1);
        assert_eq!(mirror_out.matches("a=p,").count(), 1);
    }

    #[tokio::test]
    async fn daemon_client_stops_stale_daemon_on_protocol_mismatch() {
        use std::sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        };
        use sunami_proto::{ClientRequest, DaemonEvent, read_frame, write_frame};
        use tokio::io::BufReader;
        use tokio::net::UnixListener;

        let dir = std::path::PathBuf::from(format!("/tmp/smm-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        struct DirCleanup(std::path::PathBuf);
        impl Drop for DirCleanup {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let _cleanup = DirCleanup(dir.clone());

        // 1. connect_or_autostart detects ProtocolMismatch after Hello and sends DaemonStop.
        let sock_mismatch = dir.join("m.sock");
        let listener = UnixListener::bind(&sock_mismatch).unwrap();
        let saw_stop = Arc::new(AtomicBool::new(false));
        let saw_stop_srv = Arc::clone(&saw_stop);
        let srv = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let (r, mut w) = tokio::io::split(stream);
            let mut reader = BufReader::new(r);
            let mut scratch = String::new();
            let first: Option<ClientRequest> = read_frame(&mut reader, &mut scratch).await.unwrap();
            assert!(matches!(first, Some(ClientRequest::Hello { .. })));

            write_frame(
                &mut w,
                &DaemonEvent::Error {
                    message: "protocol mismatch: client 2, daemon 1".to_string(),
                },
            )
            .await
            .unwrap();

            let next: Option<ClientRequest> = read_frame(&mut reader, &mut scratch).await.unwrap();
            if matches!(next, Some(ClientRequest::DaemonStop)) {
                saw_stop_srv.store(true, Ordering::SeqCst);
            }
            write_frame(
                &mut w,
                &DaemonEvent::CommandResult {
                    ok: true,
                    message: "Stopping sunamid".to_string(),
                    data: None,
                },
            )
            .await
            .unwrap();
        });

        let _ =
            crate::daemon_client::DaemonRpcConn::connect_or_autostart(&sock_mismatch, false).await;
        srv.await.unwrap();
        assert!(
            saw_stop.load(Ordering::SeqCst),
            "expected ClientRequest::DaemonStop after protocol mismatch"
        );

        // 2. stop_daemon sends DaemonStop directly without requiring matching Hello version.
        let sock_stop = dir.join("s.sock");
        let stop_listener = UnixListener::bind(&sock_stop).unwrap();
        let stop_srv = tokio::spawn(async move {
            let (stream, _) = stop_listener.accept().await.unwrap();
            let (r, mut w) = tokio::io::split(stream);
            let mut reader = BufReader::new(r);
            let mut scratch = String::new();
            let req: Option<ClientRequest> = read_frame(&mut reader, &mut scratch).await.unwrap();
            assert!(matches!(req, Some(ClientRequest::DaemonStop)));
            write_frame(
                &mut w,
                &DaemonEvent::CommandResult {
                    ok: true,
                    message: "Stopping sunamid".to_string(),
                    data: None,
                },
            )
            .await
            .unwrap();
        });
        let reply = crate::daemon_client::DaemonRpcConn::stop_daemon(&sock_stop)
            .await
            .unwrap();
        stop_srv.await.unwrap();
        assert!(matches!(
            reply,
            Some(DaemonEvent::CommandResult { ok: true, .. })
        ));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn xtversion_parses_libghostty_and_takes_patches_rules() {
        use crate::terminal::{TerminalIdentity, find_xtversion};

        let (id, range) = find_xtversion(b"xx\x1bP>|libghostty\x1b\\yy").unwrap();
        assert_eq!(
            id,
            TerminalIdentity::Ghostty {
                version: (1, 2, 0)
            }
        );
        assert_eq!(range, 2..18);
        assert!(id.takes_patches());
        assert!(!TerminalIdentity::Ghostty { version: (1, 1, 3) }.takes_patches());
        assert!(TerminalIdentity::Ghostty { version: (1, 2, 0) }.takes_patches());
        assert!(TerminalIdentity::Kitty { version: (0, 42, 0) }.takes_patches());
        assert!(!TerminalIdentity::WezTerm.takes_patches());
        assert!(!TerminalIdentity::Unknown.takes_patches());
    }

    #[test]
    fn renderer_patch_emits_offset_z_index_and_reuses_contained_patch() {
        let caps = TerminalCapabilities {
            identity: TerminalIdentity::Ghostty {
                version: (1, 3, 1),
            },
            transport: GraphicsTransport::Shared,
            wrapper: Wrapper::None,
            kitty_keyboard: true,
            mouse_pixels: true,
        };
        let mut renderer = TuiRenderer::with_cell_size(caps, (10, 20));
        renderer.on_frame_ready(
            BufferId(1),
            "/snp_base_1".to_string(),
            800 * 800 * 4,
            800,
            800,
            1,
        );
        let full_pane = PaneRenderSnapshot {
            pane_id: PaneId(1),
            focused: true,
            cell_rect: CellRect {
                col: 0,
                row: 0,
                cols: 80,
                rows: 40,
            },
            visible_rows: 40,
            crop_height_px: 800,
            full_pixel_rect: PixelRect {
                x: 0,
                y: 0,
                width: 800,
                height: 800,
            },
            content: PaneContentSnapshot::Web {
                buffer_id: BufferId(1),
                lifecycle: BufferLifecycle::Live,
                crash_reason: None,
                has_frame: true,
            },
        };
        let _ = renderer.render(&base_snap(vec![full_pane], None));

        // 1. First patch at x=15, y=45 -> col=1 (1-based 2), row=2 (1-based 3), X=5, Y=5, z=2, id=100000
        let mut out1 = String::new();
        assert!(renderer.render_patch_into(
            BufferId(1),
            "/snp_patch_1".to_string(),
            120 * 40 * 4,
            800,
            800,
            PixelRect {
                x: 15,
                y: 45,
                width: 120,
                height: 40,
            },
            2,
            &mut out1,
        ));
        assert!(out1.contains("\x1b[3;2H"));
        assert!(out1.contains("a=T,f=32,s=120,v=40,t=s,i=100000,p=1,C=1,z=2,X=5,Y=5,q=2;"));

        // 2. Disjoint patch gets next pool id=100001 and z=3.
        let mut out2 = String::new();
        assert!(renderer.render_patch_into(
            BufferId(1),
            "/snp_patch_2".to_string(),
            50 * 20 * 4,
            800,
            800,
            PixelRect {
                x: 300,
                y: 100,
                width: 50,
                height: 20,
            },
            3,
            &mut out2,
        ));
        assert!(out2.contains("\x1b[6;31H"));
        assert!(out2.contains("a=T,f=32,s=50,v=20,t=s,i=100001,p=1,C=1,z=3,q=2;"));

        // 3. Larger patch containing both reuses id=100000 (deleting placement first on Ghostty)
        //    and retires extra contained id=100001 via d=I.
        let mut out3 = String::new();
        assert!(renderer.render_patch_into(
            BufferId(1),
            "/snp_patch_3".to_string(),
            400 * 100 * 4,
            800,
            800,
            PixelRect {
                x: 10,
                y: 40,
                width: 400,
                height: 100,
            },
            4,
            &mut out3,
        ));
        assert!(out3.contains("\x1b_Ga=d,d=I,i=100001,q=2\x1b\\"));
        assert!(out3.contains("\x1b_Ga=d,d=i,i=100000,p=1,q=2\x1b\\"));
        assert!(out3.contains("a=T,f=32,s=400,v=100,t=s,i=100000,p=1,C=1,z=4,q=2;"));
    }

    #[test]
    fn renderer_crops_and_restores_patches_for_prompt_and_clears_on_full_frame() {
        let caps = TerminalCapabilities {
            identity: TerminalIdentity::Ghostty {
                version: (1, 3, 1),
            },
            transport: GraphicsTransport::Shared,
            wrapper: Wrapper::None,
            kitty_keyboard: true,
            mouse_pixels: true,
        };
        let mut renderer = TuiRenderer::with_cell_size(caps, (10, 20));
        renderer.on_frame_ready(
            BufferId(1),
            "/snp_base_1".to_string(),
            800 * 800 * 4,
            800,
            800,
            1,
        );
        let full_pane = PaneRenderSnapshot {
            pane_id: PaneId(1),
            focused: true,
            cell_rect: CellRect {
                col: 0,
                row: 0,
                cols: 80,
                rows: 40,
            },
            visible_rows: 40,
            crop_height_px: 800,
            full_pixel_rect: PixelRect {
                x: 0,
                y: 0,
                width: 800,
                height: 800,
            },
            content: PaneContentSnapshot::Web {
                buffer_id: BufferId(1),
                lifecycle: BufferLifecycle::Live,
                crash_reason: None,
                has_frame: true,
            },
        };
        let _ = renderer.render(&base_snap(vec![full_pane.clone()], None));

        let mut out_patch = String::new();
        assert!(renderer.render_patch_into(
            BufferId(1),
            "/snp_p_bottom".to_string(),
            100 * 40 * 4,
            800,
            800,
            PixelRect {
                x: 20,
                y: 650,
                width: 100,
                height: 40,
            },
            2,
            &mut out_patch,
        ));
        assert!(out_patch.contains("i=100000,p=1,C=1,z=2,Y=10,q=2;"));

        let prompt = PromptRenderSnapshot {
            prompt_label: "Open URL".to_string(),
            input: String::new(),
            cursor_pos: Some(0),
            total_candidates: 0,
            filtered_candidates: 0,
            selected_index: 0,
            scroll_offset: 0,
            rows: 2,
            candidates: vec![],
        };

        // Crop below patch top (600 <= 650) hides patch placement via d=i.
        let hidden_crop_pane = PaneRenderSnapshot {
            visible_rows: 30,
            crop_height_px: 600,
            ..full_pane.clone()
        };
        let hidden_out = renderer.render(&base_snap(vec![hidden_crop_pane], Some(prompt.clone())));
        assert!(hidden_out.contains("\x1b_Ga=d,d=i,i=100000,p=1,q=2\x1b\\"));

        // Partial overlap (670) re-places patch cropped to h=20 via a=p.
        let partial_crop_pane = PaneRenderSnapshot {
            visible_rows: 34,
            crop_height_px: 670,
            ..full_pane.clone()
        };
        let partial_out = renderer.render(&base_snap(vec![partial_crop_pane], Some(prompt)));
        assert!(partial_out.contains("\x1b_Ga=p,i=100000,p=1,C=1,z=2,x=0,y=0,w=100,h=20,Y=10,q=2\x1b\\"));

        // Closing prompt restores uncropped placement.
        let close_out = renderer.render(&base_snap(vec![full_pane], None));
        assert!(close_out.contains("\x1b_Ga=d,d=i,i=100000,p=1,q=2\x1b\\"));
        assert!(close_out.contains("\x1b_Ga=p,i=100000,p=1,C=1,z=2,Y=10,q=2\x1b\\"));

        // Uploading a new full frame deletes all live patches with d=I.
        renderer.on_frame_ready(
            BufferId(1),
            "/snp_base_2".to_string(),
            800 * 800 * 4,
            800,
            800,
            3,
        );
        let mut full_out = String::new();
        assert!(renderer.render_full_frame_into(BufferId(1), &mut full_out));
        assert!(full_out.contains("\x1b_Ga=d,d=I,i=100000,q=2\x1b\\"));
    }

    #[test]
    fn input_parser_handles_kitty_backtab_alt_shift_punct_and_legacy_alt_esc() {
        let mut parser = InputParser::new();

        // Kitty Shift+Tab (`CSI 9;2u`) normalizes to BackTab with shift cleared.
        let backtab = parser.feed(b"\x1b[9;2u");
        assert!(matches!(
            backtab.as_slice(),
            [ParsedTerminalInput::Key(k)] if k.code == KeyCode::BackTab && !k.modifiers.shift
        ));

        // Kitty Alt+Shift+, (`CSI 44:60;4u`) and shifted symbol (`CSI 60;4u`) map to M-<.
        let alt_lt_1 = parser.feed(b"\x1b[44:60;4u");
        assert!(matches!(
            alt_lt_1.as_slice(),
            [ParsedTerminalInput::Key(k)]
                if k.code == KeyCode::Char('<') && k.modifiers.alt && !k.modifiers.shift
        ));
        let alt_lt_2 = parser.feed(b"\x1b[60;4u");
        assert!(matches!(
            alt_lt_2.as_slice(),
            [ParsedTerminalInput::Key(k)]
                if k.code == KeyCode::Char('<') && k.modifiers.alt && !k.modifiers.shift
        ));

        // Legacy M-Esc (`\x1b\x1b`) maps to Alt+Escape.
        let alt_esc = parser.feed(b"\x1b\x1b");
        assert!(matches!(
            alt_esc.as_slice(),
            [ParsedTerminalInput::Key(k)]
                if k.code == KeyCode::Escape && k.modifiers.alt && !k.modifiers.ctrl
        ));
    }

    #[test]
    fn input_parser_preserves_kitty_repeat_and_release_in_legacy_csi() {
        use sunami_proto::KeyEventKind;

        let mut parser = InputParser::new();

        let rep = parser.feed(b"\x1b[1;1:2B");
        assert!(matches!(
            rep.as_slice(),
            [ParsedTerminalInput::Key(k)]
                if k.code == KeyCode::Down && k.kind == KeyEventKind::Repeat
        ));

        let rel = parser.feed(b"\x1b[1;1:3B");
        assert!(matches!(
            rel.as_slice(),
            [ParsedTerminalInput::Key(k)]
                if k.code == KeyCode::Down && k.kind == KeyEventKind::Release
        ));

        let f12_rel = parser.feed(b"\x1b[24;1:3~");
        assert!(matches!(
            f12_rel.as_slice(),
            [ParsedTerminalInput::Key(k)]
                if k.code == KeyCode::F(12) && k.kind == KeyEventKind::Release
        ));
    }
}
