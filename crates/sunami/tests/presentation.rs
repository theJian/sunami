use sunami::renderer::TuiRenderer;
use sunami_proto::{
    BufferId, BufferLifecycle, CellRect, InputMode, PaneContentSnapshot, PaneId, PaneRenderSnapshot, PixelRect,
    StatusBarSnapshot, WindowId,
    WindowRenderSnapshot,
};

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
