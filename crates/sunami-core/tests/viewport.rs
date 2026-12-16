use std::sync::Arc;

use sunami_core::{
    app::BrowserApp,
    engine::{MockCall, MockEngineAdapter},
    pane::map_mouse_to_viewport,
    storage::SqliteStore,
};
use sunami_proto::{
    BufferId, EngineEvent, Modifiers, MouseButton, MouseEvent, MouseEventKind, PixelRect,
    RuntimeGen, StorageContext, ViewportSpec, WindowId,
};

type App = BrowserApp<MockEngineAdapter>;

fn app(root: &tempfile::TempDir) -> App {
    BrowserApp::new(
        Arc::new(MockEngineAdapter::new()),
        root.path().into(),
        root.path().into(),
        SqliteStore::open_in_memory().unwrap(),
    )
    .unwrap()
}

async fn attach(app: &mut App, cols: u16) -> WindowId {
    app.attach_window(
        cols,
        30,
        10,
        20,
        1.0,
        vec![],
        StorageContext::Profile {
            name: "work".into(),
        },
        None,
        true,
    )
    .await
    .unwrap()
    .0
}

fn assert_owner(app: &App, win: WindowId) {
    assert_eq!(
        app.viewport_owners.owner(BufferId(1)),
        Some((win, app.windows[&win].pane_tree.focused_pane)),
    );
}

fn resize_widths(app: &App) -> Vec<u32> {
    app.engine
        .calls()
        .into_iter()
        .filter_map(|call| match call {
            MockCall::ResizeViewport { width_px, .. } => Some(width_px),
            _ => None,
        })
        .collect()
}

fn assert_partial(app: &App, expected: bool) {
    let actual = app
        .engine
        .calls()
        .into_iter()
        .rev()
        .find_map(|call| match call {
            MockCall::SetPainting {
                buffer_id: BufferId(1),
                enabled: true,
                allow_partial,
                ..
            } => Some(allow_partial),
            _ => None,
        });
    assert_eq!(actual, Some(expected));
}

#[tokio::test]
async fn owner_detach_reassigns_surface_and_surviving_resizes_do_not_force_captures() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = app(&dir);
    let first = attach(&mut app, 100).await;
    let second = attach(&mut app, 60).await;
    assert_owner(&app, second);
    assert_partial(&app, false);
    app.engine.clear_calls();
    app.detach_window(second).await.unwrap();
    assert_owner(&app, first);
    assert_partial(&app, true);
    assert_eq!(resize_widths(&app), vec![1000]);
    assert!(
        app.engine
            .calls()
            .iter()
            .any(|c| matches!(c, MockCall::RequestFullFrame { .. }))
    );
    app.engine.clear_calls();
    for cols in [110, 110, 120] {
        app.resize_window(first, cols, 30, 10, 20, 1.0)
            .await
            .unwrap();
    }
    assert_eq!(resize_widths(&app), vec![1100, 1200]);
    assert!(
        !app.engine
            .calls()
            .iter()
            .any(|c| matches!(c, MockCall::RequestFullFrame { .. }))
    );
}

#[tokio::test]
async fn transfer_uses_recent_focus_and_recomputes_partial_eligibility_on_nonowner_resize() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = app(&dir);
    let a = attach(&mut app, 100).await;
    let b = attach(&mut app, 60).await;
    let c = attach(&mut app, 70).await;
    app.focus_window(a, true).await.unwrap();
    app.focus_window(a, false).await.unwrap();
    assert_owner(&app, a);
    app.run_named_command(Some(a), None, "list-buffers", &[])
        .await
        .unwrap();
    assert_owner(&app, c);
    app.engine.clear_calls();
    app.resize_window(b, 70, 30, 10, 20, 1.0).await.unwrap();
    assert_owner(&app, c);
    assert_partial(&app, true);
    assert!(resize_widths(&app).is_empty());
    app.resize_window(b, 80, 30, 10, 20, 1.0).await.unwrap();
    assert_partial(&app, false);
    app.handle_mouse_input(b, mouse(MouseEventKind::Down, 10, 10))
        .await
        .unwrap();
    assert_owner(&app, b);
    assert_eq!(resize_widths(&app), vec![800]);
    app.run_named_command(
        Some(b),
        None,
        "set-url-new-buffer",
        &["https://example.test".into()],
    )
    .await
    .unwrap();
    assert_owner(&app, c);
    assert_eq!(resize_widths(&app), vec![800, 700]);
    app.detach_window(c).await.unwrap();
    assert_eq!(app.viewport_owners.owner(BufferId(1)), None);
}

#[tokio::test]
async fn split_and_close_reconcile_mirrored_buffer_once() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = app(&dir);
    let win = attach(&mut app, 100).await;
    app.run_named_command(Some(win), None, "split-vertical", &[])
        .await
        .unwrap();
    assert_partial(&app, false);
    assert_eq!(resize_widths(&app).len(), 1);
    app.run_named_command(Some(win), None, "close-pane", &[])
        .await
        .unwrap();
    assert_partial(&app, true);
    assert_owner(&app, win);
    assert_eq!(resize_widths(&app).last(), Some(&1000));
}

fn mouse(kind: MouseEventKind, x_px: u32, y_px: u32) -> MouseEvent {
    MouseEvent {
        kind,
        x_px,
        y_px,
        button: MouseButton::Left,
        modifiers: Modifiers::default(),
        delta_x: 0,
        delta_y: 0,
    }
}

#[tokio::test]
async fn disabled_window_ignores_late_mouse_input_and_does_not_take_ownership() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = app(&dir);
    let first = attach(&mut app, 80).await;
    let second = attach(&mut app, 100).await;
    assert!(app.windows[&first].mouse_enabled);
    app.run_named_command(Some(first), None, "toggle-mouse-mode", &[])
        .await
        .unwrap();
    assert!(!app.windows[&first].mouse_enabled);
    assert!(app.windows[&second].mouse_enabled);
    app.engine.clear_calls();
    for kind in [
        MouseEventKind::Down,
        MouseEventKind::Drag,
        MouseEventKind::Up,
        MouseEventKind::Wheel,
    ] {
        let effects = app
            .handle_mouse_input(first, mouse(kind, 30, 40))
            .await
            .unwrap();
        assert!(effects.is_empty());
    }
    assert!(app.engine.calls().is_empty());
    assert_owner(&app, second);
}

#[tokio::test]
async fn hover_reuses_the_live_cursor_and_ignores_stale_or_repeated_updates() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = app(&dir);
    let win = attach(&mut app, 80).await;
    let buffer_id = BufferId(1);
    let generation = app.buffers[&buffer_id].active_runtime.unwrap();
    let cursor = |runtime_gen, shape: &str| EngineEvent::CursorChanged {
        buffer_id,
        runtime_gen,
        cursor: shape.into(),
    };
    // Chromium can report a cursor before the first terminal move.
    app.handle_engine_event(cursor(generation, "hand"))
        .await
        .unwrap();
    assert!(app.sync_pointers().await.is_empty());
    app.handle_mouse_input(win, mouse(MouseEventKind::Move, 40, 20))
        .await
        .unwrap();
    assert_eq!(app.sync_pointers().await, [(win, "hand".to_owned())]);

    app.engine.clear_calls();
    app.handle_engine_event(cursor(generation, "hand"))
        .await
        .unwrap();
    app.handle_engine_event(cursor(RuntimeGen(generation.0 + 1), "text"))
        .await
        .unwrap();
    app.snapshot_for_window(win).unwrap();
    assert!(app.sync_pointers().await.is_empty());
    assert!(app.engine.calls().is_empty());

    app.focus_window(win, false).await.unwrap();
    assert_eq!(app.sync_pointers().await, [(win, "default".to_owned())]);
    app.handle_engine_event(cursor(generation, "text"))
        .await
        .unwrap();
    assert!(app.sync_pointers().await.is_empty());
}

#[tokio::test]
async fn focus_loss_releases_the_button_and_discards_orphan_drag_and_up() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = app(&dir);
    let win = attach(&mut app, 80).await;
    app.handle_mouse_input(win, mouse(MouseEventKind::Down, 10, 10))
        .await
        .unwrap();
    app.engine.clear_calls();
    app.focus_window(win, false).await.unwrap();
    assert!(matches!(
        app.engine.calls().as_slice(),
        [MockCall::SendInput { .. }]
    ));
    app.focus_window(win, true).await.unwrap();
    app.engine.clear_calls();
    for kind in [MouseEventKind::Drag, MouseEventKind::Up] {
        app.handle_mouse_input(win, mouse(kind, 50, 50))
            .await
            .unwrap();
    }
    assert!(app.engine.calls().is_empty());
}

#[test]
fn mouse_maps_scaled_placement_to_owners_css_coordinates() {
    let pane = PixelRect {
        x: 50,
        y: 40,
        width: 1000,
        height: 580,
    };
    let owner = ViewportSpec {
        width_px: 600,
        height_px: 380,
        dpr: 2.0,
    };
    let mid = map_mouse_to_viewport(mouse(MouseEventKind::Move, 550, 330), pane, owner);
    assert_eq!((mid.x_px, mid.y_px), (150, 95));
    let edge = map_mouse_to_viewport(mouse(MouseEventKind::Wheel, 1049, 619), pane, owner);
    assert_eq!((edge.x_px, edge.y_px), (299, 189));
}
