pub mod daemon_client;
pub mod input_parser;
pub mod kitty_gfx;
pub mod renderer;
pub mod terminal;

#[cfg(test)]
mod tests {
    use sunami_proto::{
        BufferId, BufferLifecycle, InputMode, KeyCode, KeyEventKind, MouseButton, MouseEventKind,
        PaneContentSnapshot, PaneId, PaneRenderSnapshot, PixelRect, CellRect,
        PromptCandidateSnapshot, PromptRenderSnapshot, StatusBarSnapshot, WindowId,
        WindowRenderSnapshot,
    };

    use crate::input_parser::{InputParser, ParsedTerminalInput};
    use crate::kitty_gfx::{PlacementRect, encode_shm_transmit_and_place};
    use crate::renderer::TuiRenderer;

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

        // SGR-Pixels mouse press (`CSI <0;320;180M`) and wheel down (`CSI <65;320;180M`).
        let mouse_down = parser.feed(b"\x1b[<0;320;180M");
        match &mouse_down[0] {
            ParsedTerminalInput::Mouse(m) => {
                assert_eq!(m.kind, MouseEventKind::Down);
                assert_eq!(m.button, MouseButton::Left);
                assert_eq!(m.x_px, 320);
                assert_eq!(m.y_px, 180);
            }
            other => panic!("unexpected: {other:?}"),
        }
    }

    #[test]
    fn kitty_gfx_encodes_shm_and_prompt_crop() {
        let seq = encode_shm_transmit_and_place(
            "/sn_1a_2",
            PlacementRect {
                col: 0,
                row: 0,
                cols: 80,
                rows: 24,
                img_w: 800,
                img_h: 720,
                crop_h: 480,
                img_id: 1,
                placement_id: 1,
            },
        );
        assert!(seq.contains("a=T,f=32,t=s,s=800,v=720,x=0,y=0,w=800,h=480,c=80,r=24,i=1,p=1,C=1,q=2;"));
        assert!(seq.contains("L3NuXzFhXzI=")); // base64("/sn_1a_2")
    }

    #[test]
    fn renderer_outputs_sync_update_cropped_placement_prompt_and_status() {
        let mut renderer = TuiRenderer::default();
        renderer.on_frame_ready(BufferId(1), "/sn_test_1".to_string(), 800, 800, 1);

        let snap = WindowRenderSnapshot {
            window_id: WindowId(1),
            cols: 80,
            rows: 41,
            focused_pane: PaneId(1),
            panes: vec![PaneRenderSnapshot {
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
            }],
            borders: vec![],
            prompt: Some(PromptRenderSnapshot {
                prompt_label: "Open URL".to_string(),
                input: "nyxt".to_string(),
                cursor_pos: 4,
                total_candidates: 10,
                filtered_candidates: 1,
                selected_index: 0,
                scroll_offset: 0,
                max_rows: 10,
                alt_actions_active: false,
                candidates: vec![PromptCandidateSnapshot {
                    id: "1".to_string(),
                    primary: "Nyxt Browser".to_string(),
                    secondary: "https://nyxt.atlas.engineer".to_string(),
                    source_label: "Bookmark".to_string(),
                    marked: true,
                    selected: true,
                }],
            }),
            status_bar: StatusBarSnapshot {
                input_mode: InputMode::Prompt,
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
        };

        let out = renderer.render(&snap);
        assert!(out.starts_with("\x1b[?2026h"));
        assert!(out.ends_with("\x1b[?2026l"));
        assert!(out.contains("h=600,c=80,r=30"));
        assert!(out.contains("Open URL (1/10) > nyxt"));
        assert!(out.contains("* [Bookmark] Nyxt Browser"));
        assert!(out.contains("PROMPT"));
    }
}
