use std::time::Duration;

use sunami::renderer::TuiRenderer;
use sunami::terminal::{TerminalCapabilities, TerminalIdentity};
use sunami_proto::{
    BufferId, BufferLifecycle, CellRect, InputMode, InternalBufferKind,
    InternalBufferRenderSnapshot, PaneContentSnapshot, PaneId, PaneRenderSnapshot, PixelRect,
    PromptCandidateSnapshot, PromptRenderSnapshot, StatusBarSnapshot, WindowId,
    WindowRenderSnapshot,
};
use unicode_width::UnicodeWidthStr;

fn snapshot(ids: &[BufferId]) -> WindowRenderSnapshot {
    let panes = ids
        .iter()
        .enumerate()
        .map(|(i, &buffer_id)| PaneRenderSnapshot {
            pane_id: PaneId(i as u64 + 1),
            focused: i == 0,
            cell_rect: CellRect {
                col: i as u16 * 41,
                row: 0,
                cols: 40,
                rows: 30,
            },
            visible_rows: 30,
            crop_height_px: 600,
            full_pixel_rect: PixelRect {
                x: i as u32 * 410,
                y: 0,
                width: 400,
                height: 600,
            },
            content: PaneContentSnapshot::Web {
                buffer_id,
                lifecycle: BufferLifecycle::Live,
                crash_reason: None,
                has_frame: true,
            },
        })
        .collect();
    WindowRenderSnapshot {
        window_id: WindowId(1),
        cols: 81,
        rows: 31,
        focused_pane: PaneId(1),
        panes,
        borders: vec![],
        prompt: None,
        status_bar: StatusBarSnapshot {
            input_mode: InputMode::Normal,
            context_badge: "work".into(),
            loading: false,
            progress_pct: 100,
            title: "Page".into(),
            url: "https://example.test".into(),
            active_modes: vec![],
            mouse_enabled: false,
            ssh_disconnected: false,
            buffer_index: 1,
            buffer_count: ids.len(),
            echo_message: None,
        },
    }
}

fn base(renderer: &mut TuiRenderer, id: BufferId, seq: u64) -> String {
    renderer.on_frame_ready(
        id,
        format!("/sunami-test-b-{seq}"),
        400 * 600 * 4,
        400,
        600,
        seq,
    );
    let mut out = String::new();
    renderer.render_full_frame_into(id, &mut out);
    out
}

fn progress_renderer(identity: TerminalIdentity) -> TuiRenderer {
    TuiRenderer::new(TerminalCapabilities {
        identity,
        ..TerminalCapabilities::default()
    })
}

fn status_percent(seq: &str) -> u8 {
    let (_, status) = seq.split_once('⟳').unwrap();
    let (percent, _) = status.split_once('%').unwrap();
    percent.parse().unwrap()
}

fn assert_status_bar(snap: &WindowRenderSnapshot, left: &str, right: &str) {
    let out = progress_renderer(TerminalIdentity::Unknown).render(snap);
    let start = format!("\x1b[{};1H", snap.rows);
    let (_, row) = out.rsplit_once(&start).unwrap();
    let pad = usize::from(snap.cols) - left.width() - right.width();
    assert_eq!(
        row,
        format!("\x1b[0m{left}{}{right}\x1b[?2026l", " ".repeat(pad))
    );
}

#[test]
fn status_bar_uses_plain_text_with_mode_on_the_left_and_context_on_the_right() {
    let mut snap = snapshot(&[BufferId(1)]);
    for (mode, badge) in [
        (InputMode::Normal, "[NORMAL]"),
        (InputMode::Insert, "[INSERT]"),
        (InputMode::Passthrough, "[PASSTHROUGH]"),
        (InputMode::Prompt, "[PROMPT]"),
        (InputMode::Hint, "[HINT]"),
    ] {
        snap.status_bar.input_mode = mode;
        assert_status_bar(
            &snap,
            &format!("{badge} Page — https://example.test"),
            "[work] [1/1]",
        );
    }

    snap.status_bar.input_mode = InputMode::Normal;
    snap.status_bar.context_badge = "default".into();
    snap.status_bar.active_modes = vec!["blk".into()];
    snap.status_bar.mouse_enabled = true;
    snap.status_bar.title.clear();
    assert_status_bar(
        &snap,
        "[NORMAL] https://example.test",
        "[default] [blk] [M] [1/1]",
    );

    snap.status_bar.context_badge = "ssh:host".into();
    snap.status_bar.ssh_disconnected = true;
    snap.status_bar.loading = true;
    snap.status_bar.progress_pct = 45;
    snap.status_bar.echo_message = Some("Reconnecting".into());
    assert_status_bar(
        &snap,
        "[NORMAL] [SSH DISCONNECTED] ⟳45% Reconnecting",
        "[ssh:host] [blk] [M] [1/1]",
    );
}

#[test]
fn narrow_status_bar_clips_wide_titles_before_badges_and_preserves_mode() {
    let mut snap = snapshot(&[BufferId(1)]);
    snap.status_bar.context_badge = "PRIVATE".into();
    snap.status_bar.title = "主页".into();
    snap.cols = 28;
    assert_status_bar(&snap, "[NORMAL] 主", "[PRIVATE] [1/1]");
    snap.cols = 8;
    assert_status_bar(&snap, "[NORMAL]", "");
}

#[test]
fn prompt_menu_uses_terminal_palette_and_default_colors() {
    let mut snap = snapshot(&[BufferId(1)]);
    snap.status_bar.input_mode = InputMode::Prompt;
    snap.prompt = Some(PromptRenderSnapshot {
        prompt_label: "Execute Command".into(),
        input: "re".into(),
        cursor_pos: 2,
        total_candidates: 2,
        filtered_candidates: 2,
        selected_index: 0,
        scroll_offset: 0,
        rows: 3,
        alt_actions_active: false,
        confirmation: false,
        candidates: vec![
            PromptCandidateSnapshot {
                id: "reload-config".into(),
                source_label: "Command".into(),
                primary: "reload-config".into(),
                secondary: "Reload config".into(),
                selected: true,
                marked: false,
            },
            PromptCandidateSnapshot {
                id: "reload".into(),
                source_label: "Command".into(),
                primary: "reload".into(),
                secondary: "Reload page".into(),
                selected: false,
                marked: false,
            },
        ],
    });

    let mut renderer = TuiRenderer::default();
    let out = renderer.render(&snap);
    let start = out.rfind("\x1b[28;1H").unwrap();
    let end = out[start..].find("\x1b[31;1H").unwrap() + start;
    let prompt_out = &out[start..end];
    assert!(!prompt_out.contains("38;5;") && !prompt_out.contains("48;5;"));

    let (header, rest) = prompt_out.split_once("\x1b[29;1H").unwrap();
    assert!(
        header.starts_with("\x1b[28;1H\x1b[0m Execute Command (2/2) > re\x1b[7m \x1b[27m"),
        "{header:?}"
    );
    let (selected_body, unselected_body) = rest.split_once("\x1b[30;1H").unwrap();
    let selected_row = format!("\x1b[29;1H{selected_body}");
    let unselected_row = format!("\x1b[30;1H{unselected_body}");
    assert!(
        selected_row.starts_with("\x1b[29;1H\x1b[0;1;36m  [Command] "),
        "{selected_row:?}"
    );
    assert!(selected_row.ends_with("\x1b[0m"), "{selected_row:?}");
    assert!(
        unselected_row.starts_with("\x1b[30;1H\x1b[0m  [Command] "),
        "{unselected_row:?}"
    );
    assert!(
        !unselected_row["\x1b[30;1H\x1b[0m".len()..].contains('\x1b'),
        "{unselected_row:?}"
    );

    let prompt = snap.prompt.as_mut().unwrap();
    prompt.filtered_candidates = 0;
    prompt.candidates.clear();
    prompt.rows = 2;
    let empty_out = renderer.render(&snap);
    let empty_start = empty_out.rfind("\x1b[29;1H").unwrap();
    let empty_end = empty_out[empty_start..].find("\x1b[31;1H").unwrap() + empty_start;
    let empty_prompt = &empty_out[empty_start..empty_end];
    assert!(!empty_prompt.contains("38;5;") && !empty_prompt.contains("48;5;"));

    let (_, empty_body) = empty_prompt.split_once("\x1b[30;1H").unwrap();
    let empty_row = format!("\x1b[30;1H{empty_body}");
    assert!(
        empty_row.starts_with("\x1b[30;1H\x1b[0;2m  (no matches - Enter submits raw input)"),
        "{empty_row:?}"
    );
    assert!(empty_row.ends_with("\x1b[0m"), "{empty_row:?}");
}

#[test]
fn native_progress_advances_between_milestones_and_lingers_only_after_success() {
    let mut snap = snapshot(&[BufferId(1)]);
    let mut renderer = progress_renderer(TerminalIdentity::Ghostty { version: (1, 2, 0) });
    assert!(!renderer.render(&snap).contains("\x1b]9;4;"));
    assert!(renderer.progress_deadline().is_none());

    snap.status_bar.loading = true;
    snap.status_bar.progress_pct = 5;
    let start = renderer.render(&snap);
    assert!(start.contains("\x1b]9;4;1;8\x1b\\") && start.contains("⟳8%"));
    let first = renderer.progress_deadline().unwrap();
    assert!(!renderer.render(&snap).contains("\x1b]9;4;"));
    assert_eq!(renderer.progress_deadline(), Some(first));
    let tick = renderer
        .render_progress(first + Duration::from_millis(500))
        .unwrap();
    let pct = status_percent(&tick);
    assert!((9..45).contains(&pct));
    assert!(tick.contains(&format!("\x1b]9;4;1;{pct}\x1b\\")));
    assert!(!tick.contains("\x1b_G"));

    snap.status_bar.progress_pct = 75;
    assert!(renderer.render(&snap).contains(&format!("⟳{pct}%")));
    let milestone = renderer.progress_deadline().unwrap() + Duration::from_millis(250);
    let advanced = renderer.render_progress(milestone).unwrap();
    assert!((75..95).contains(&status_percent(&advanced)));
    let slow = renderer
        .render_progress(milestone + Duration::from_secs(20))
        .unwrap();
    assert!(slow.contains("⟳95%"));
    let keepalive = renderer.progress_deadline().unwrap();
    assert_eq!(
        renderer.render_progress(keepalive).unwrap(),
        "\x1b]9;4;1;95\x1b\\"
    );

    snap.status_bar.progress_pct = 8;
    assert!(renderer.render(&snap).contains("\x1b]9;4;1;8\x1b\\"));
    snap.status_bar.loading = false;
    snap.status_bar.progress_pct = 100;
    renderer.render(&snap);
    let done = renderer.progress_deadline().unwrap() + Duration::from_millis(250);
    assert_eq!(
        renderer.render_progress(done).unwrap(),
        "\x1b]9;4;1;100\x1b\\"
    );
    renderer.render(&snap);
    assert!(
        renderer
            .render_progress(done + Duration::from_millis(150))
            .is_none()
    );
    assert_eq!(
        renderer
            .render_progress(done + Duration::from_millis(200))
            .unwrap(),
        "\x1b]9;4;0\x1b\\"
    );
    assert!(renderer.progress_deadline().is_none());
}

#[test]
fn native_progress_tracks_focus_and_cancels_pending_completion_on_reload() {
    let mut snap = snapshot(&[BufferId(1), BufferId(2)]);
    let mut renderer = progress_renderer(TerminalIdentity::Kitty {
        version: (0, 47, 0),
    });
    snap.status_bar.loading = true;
    snap.status_bar.progress_pct = 75;
    assert!(renderer.render(&snap).contains("\x1b]9;4;1;75\x1b\\"));

    snap.focused_pane = PaneId(2);
    snap.status_bar.loading = false;
    snap.status_bar.progress_pct = 100;
    assert!(renderer.render(&snap).contains("\x1b]9;4;0\x1b\\"));
    assert!(renderer.progress_deadline().is_none());
    snap.status_bar.loading = true;
    snap.status_bar.progress_pct = 8;
    renderer.render(&snap);
    snap.status_bar.loading = false;
    snap.status_bar.progress_pct = 100;
    renderer.render(&snap);
    let old_deadline = renderer.progress_deadline().unwrap() + Duration::from_millis(500);
    snap.status_bar.loading = true;
    snap.status_bar.progress_pct = 8;
    assert!(renderer.render(&snap).contains("\x1b]9;4;1;8\x1b\\"));
    let reloading = renderer.render_progress(old_deadline).unwrap();
    assert!((9..95).contains(&status_percent(&reloading)));
    snap.status_bar.loading = false;
    snap.status_bar.progress_pct = 0;
    assert!(renderer.render(&snap).contains("\x1b]9;4;0\x1b\\"));
    assert!(renderer.progress_deadline().is_none());
}

#[test]
fn other_terminals_keep_the_status_percentage_without_osc_or_a_timer() {
    let mut snap = snapshot(&[BufferId(1)]);
    snap.status_bar.loading = true;
    snap.status_bar.progress_pct = 45;
    for identity in [
        TerminalIdentity::Unknown,
        TerminalIdentity::WezTerm,
        TerminalIdentity::Ghostty { version: (1, 1, 3) },
        TerminalIdentity::Kitty {
            version: (0, 46, 0),
        },
    ] {
        let mut renderer = progress_renderer(identity);
        let seq = renderer.render(&snap);
        assert!(seq.contains("⟳45%"));
        assert!(!seq.contains("\x1b]9;4;"));
        assert!(renderer.progress_deadline().is_none());
    }
}

fn patch(renderer: &mut TuiRenderer, id: BufferId, y: u32, seq: u64) -> Option<String> {
    let mut out = String::new();
    renderer
        .render_patch_into(
            id,
            format!("/sunami-test-p-{seq}"),
            400,
            400,
            600,
            PixelRect {
                x: 10,
                y,
                width: 10,
                height: 10,
            },
            seq,
            &mut out,
        )
        .then_some(out)
}

#[test]
fn image_ids_do_not_alias_between_panes_or_large_buffer_ids() {
    let mut renderer = TuiRenderer::default();
    let a = BufferId(100_000);
    let b = BufferId(100_000 + (1u64 << 32));
    let mut snap = snapshot(&[a, b]);
    renderer.render(&snap);
    assert!(base(&mut renderer, a, 1).contains("i=1,p=1,"));
    assert!(base(&mut renderer, b, 1).contains("i=2,p=2,"));
    assert!(
        patch(&mut renderer, a, 10, 2)
            .unwrap()
            .contains("i=100000,p=1,")
    );
    assert!(
        patch(&mut renderer, b, 10, 2)
            .unwrap()
            .contains("i=100001,p=1,")
    );
    snap.panes.remove(0);
    let removed = renderer.render(&snap);
    assert!(removed.contains("d=I,i=1,"));
    assert!(removed.contains("d=I,i=100000,"));
    assert!(!removed.contains("d=I,i=100001,"));
    assert!(
        patch(&mut renderer, b, 10, 3)
            .unwrap()
            .contains("i=100001,p=1,")
    );
}

#[test]
fn rejected_delta_invalidates_successors_until_one_new_base_arrives() {
    let mut renderer = TuiRenderer::default();
    let id = BufferId(1);
    let mut snap = snapshot(&[id]);
    snap.panes[0].visible_rows = 20;
    snap.panes[0].crop_height_px = 400;
    renderer.render(&snap);
    base(&mut renderer, id, 1);
    assert!(patch(&mut renderer, id, 510, 2).is_none());
    assert_eq!(renderer.take_refresh_requests(), vec![id]);
    assert!(patch(&mut renderer, id, 20, 3).is_none());
    assert!(renderer.take_refresh_requests().is_empty());
    assert_eq!(renderer.take_acked_frames().len(), 3);
    assert!(base(&mut renderer, id, 4).contains("a=T"));
    assert!(patch(&mut renderer, id, 20, 5).is_some());
    assert!(renderer.take_refresh_requests().is_empty());
}

#[test]
fn failed_full_frame_rearms_the_refresh_request() {
    use sunami::terminal::{GraphicsTransport, TerminalCapabilities};
    let mut renderer = TuiRenderer::new(TerminalCapabilities {
        transport: GraphicsTransport::File,
        ..Default::default()
    });
    let id = BufferId(1);
    renderer.render(&snapshot(&[id]));
    for seq in 1..=2 {
        // File transport must actually read the (missing) SHM payload.
        base(&mut renderer, id, seq);
        assert_eq!(renderer.take_refresh_requests(), vec![id]);
        assert!(renderer.take_refresh_requests().is_empty());
        assert_eq!(renderer.take_acked_frames().len(), 1);
    }
}

#[test]
fn hidden_frames_release_their_slots_and_reveal_requests_one_replacement() {
    let mut renderer = TuiRenderer::default();
    let id = BufferId(1);
    let shown = snapshot(&[id]);
    renderer.render(&shown);
    base(&mut renderer, id, 1);
    let mut hidden = shown.clone();
    hidden.panes[0].visible_rows = 0;
    hidden.panes[0].crop_height_px = 0;
    renderer.render(&hidden);
    assert!(base(&mut renderer, id, 2).is_empty());
    assert!(patch(&mut renderer, id, 10, 3).is_none());
    assert_eq!(renderer.take_acked_frames().len(), 3);
    assert!(renderer.take_refresh_requests().is_empty());
    renderer.render(&shown);
    assert_eq!(renderer.take_refresh_requests(), vec![id]);
    renderer.render(&shown);
    assert!(renderer.take_refresh_requests().is_empty());
    assert!(base(&mut renderer, id, 4).contains("a=T"));
}

#[test]
fn scaled_resize_reuses_uploaded_image_without_waiting_for_repaint() {
    let mut renderer = TuiRenderer::default();
    let id = BufferId(1);
    let mut snap = snapshot(&[id]);
    renderer.render(&snap);
    base(&mut renderer, id, 1);
    snap.cols = 60;
    snap.panes[0].cell_rect.cols = 60;
    snap.panes[0].full_pixel_rect.width = 600;
    let out = renderer.render(&snap);
    assert!(out.contains("a=p,x=0,y=0,w=400,h=600,c=60,r=30,i=1,"));
    assert!(renderer.take_refresh_requests().is_empty());
    assert!(patch(&mut renderer, id, 30, 2).is_none());
    assert_eq!(renderer.take_refresh_requests(), vec![id]);
}

#[test]
fn terminal_text_normalizes_controls_before_clipping_and_preserves_unicode_cursor() {
    let mut snap = snapshot(&[BufferId(1)]);
    snap.status_bar.title = "Title\x1b]0;bad\x07".into();
    snap.status_bar.context_badge = "work\r".into();
    snap.status_bar.active_modes = vec!["test\u{009b}".into()];
    snap.panes[0].content = PaneContentSnapshot::Internal(InternalBufferRenderSnapshot {
        kind: InternalBufferKind::Buffers,
        title: "Header\x1b]".into(),
        scroll_offset: 0,
        selected_line: 0,
        lines: vec!["First\tline\n".into()],
    });
    snap.prompt = Some(PromptRenderSnapshot {
        prompt_label: "Open\x1b]".into(),
        input: "路\u{009b}径\n".into(),
        cursor_pos: "路\u{009b}".len(),
        total_candidates: 1,
        filtered_candidates: 1,
        selected_index: 0,
        scroll_offset: 0,
        rows: 2,
        alt_actions_active: false,
        confirmation: false,
        candidates: vec![PromptCandidateSnapshot {
            id: "1".into(),
            source_label: "Web".into(),
            primary: "One\x1b]".into(),
            secondary: "Two\n".into(),
            selected: true,
            marked: false,
        }],
    });
    let out = TuiRenderer::default().render(&snap);
    assert!(!out.contains(['\r', '\n', '\x07', '\t', '\u{009b}']));
    assert!(!out.contains("\x1b]"));
    assert!(out.contains("First line"));
    assert!(out.contains("路 \x1b[7m径\x1b[27m "));
}
