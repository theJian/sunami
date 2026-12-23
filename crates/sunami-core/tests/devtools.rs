use std::sync::Arc;

use sunami_core::{app::BrowserApp, engine::MockEngineAdapter, storage::SqliteStore};
use sunami_proto::{BufferId, DevToolsTarget, EngineEvent, RuntimeGen, StorageContext, WindowId};

type App = BrowserApp<MockEngineAdapter>;

fn new_app(dir: &tempfile::TempDir) -> App {
    App::new(
        Arc::new(MockEngineAdapter::new()),
        dir.path().into(),
        dir.path().into(),
        SqliteStore::open_in_memory().unwrap(),
    )
    .unwrap()
}

async fn attach(app: &mut App, name: &str, urls: Vec<String>) -> (WindowId, BufferId) {
    let context = StorageContext::Profile { name: name.into() };
    let (wid, _) = app
        .attach_window(100, 30, 10, 20, 1.0, urls, context, None, true)
        .await
        .unwrap();
    (wid, app.windows[&wid].last_focused_web_buffer.unwrap())
}
async fn fixture(dir: &tempfile::TempDir) -> (App, WindowId, BufferId) {
    let mut app = new_app(dir);
    let (wid, id) = attach(&mut app, "home", vec!["https://example.test/".into()]).await;
    app.engine
        .state
        .lock()
        .unwrap()
        .devtools_targets
        .push(DevToolsTarget {
            buffer_id: id,
            runtime_gen: RuntimeGen(1),
            id: "target".into(),
            title: String::new(),
            url: String::new(),
            web_socket_debugger_url: None,
            devtools_frontend_url: None,
        });
    (app, wid, id)
}

async fn command(app: &mut App, wid: WindowId, name: &str) {
    let (ok, msg, _, _) = app
        .run_named_command(Some(wid), None, name, &[])
        .await
        .unwrap();
    assert!(ok, "{msg}");
}

#[tokio::test]
async fn nested_inspection_is_transient() {
    let dir = tempfile::tempdir().unwrap();
    let (mut app, wid, id) = fixture(&dir).await;
    command(&mut app, wid, "split-vertical").await;
    let before = serde_json::to_value(app.session_snapshot()).unwrap();
    for _ in 0..3 {
        command(&mut app, wid, "toggle-devtools").await;
        assert_eq!(app.windows[&wid].pane_tree.root.leaf_count(), 3);
        assert_eq!(
            serde_json::to_value(app.session_snapshot()).unwrap(),
            before
        );
        command(&mut app, wid, "close-pane").await;
        assert_eq!(app.buffers.len(), 1);
    }
    command(&mut app, wid, "toggle-devtools").await;
    for generation in [0, 1] {
        app.handle_engine_event(EngineEvent::RuntimeDestroyed {
            buffer_id: id,
            runtime_gen: RuntimeGen(generation),
        })
        .await
        .unwrap();
        assert_eq!(app.buffers.len(), if generation == 0 { 2 } else { 1 });
    }
    assert_eq!(app.windows[&wid].pane_tree.root.leaf_count(), 2);
}

#[tokio::test]
async fn inspector_does_not_survive_its_owner() {
    for action in ["detach", "worker", "delete", "crash"] {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, wid, id) = fixture(&dir).await;
        command(&mut app, wid, "toggle-devtools").await;
        match action {
            "detach" => app.detach_window(wid).await.unwrap(),
            "worker" => {
                app.handle_engine_worker_exit().await;
            }
            "delete" => app.delete_buffer(id).await.unwrap(),
            _ => {
                app.handle_engine_event(EngineEvent::RuntimeCrashed {
                    buffer_id: id,
                    runtime_gen: RuntimeGen(1),
                    reason: "gone".into(),
                    exit_code: 1,
                })
                .await
                .unwrap();
            }
        }
        assert!(!app.buffers.values().any(|b| b.is_devtools), "{action}");
    }
}

#[tokio::test]
async fn inspector_probe_is_per_open_and_per_window() {
    let dir = tempfile::tempdir().unwrap();
    let (mut app, wid, _) = fixture(&dir).await;
    let (other, _) = attach(&mut app, "other", vec!["https://other.test/".into()]).await;
    let mut old = BufferId(0);
    for _ in 0..2 {
        let (_, _, _, effects) = app
            .run_named_command(Some(wid), None, "toggle-devtools", &[])
            .await
            .unwrap();
        let host = app.buffers.values().find(|b| b.is_devtools).unwrap().id;
        assert!(effects.iter().any(|effect| matches!(effect,
            sunami_core::app::AppEffect::QueryBackground { window_id, host: token }
                if *window_id == wid && *token == host)));
        assert_eq!(app.take_theme_probe(other, host), None);
        assert_eq!(app.take_theme_probe(wid, old), None);
        assert_eq!(app.take_theme_probe(wid, host), Some(RuntimeGen(1)));
        assert_eq!(app.take_theme_probe(wid, host), None);
        command(&mut app, wid, "toggle-devtools").await;
        assert_eq!(app.take_theme_probe(wid, host), None);
        old = host;
    }
}

#[tokio::test]
async fn bottom_geometry_survives_resize() {
    let dir = tempfile::tempdir().unwrap();
    let (mut app, wid, _) = fixture(&dir).await;
    command(&mut app, wid, "toggle-devtools").await;
    for (rows, page, inspector) in [
        (52, 31, 20),
        (53, 31, 21),
        (2, 1, 0),
        (3, 1, 1),
        (4, 2, 1),
        (52, 31, 20),
    ] {
        app.resize_window(wid, 100, rows, 10, 20, 1.0)
            .await
            .unwrap();
        let panes = app.windows[&wid].pane_tree.root.leaves();
        assert_eq!(
            (panes[0].cell_rect.rows, panes[1].cell_rect.rows),
            (page, inspector)
        );
    }
    command(&mut app, wid, "toggle-devtools").await;
    command(&mut app, wid, "split-horizontal").await;
    let panes = app.windows[&wid].pane_tree.root.leaves();
    assert_eq!((panes[0].cell_rect.rows, panes[1].cell_rect.rows), (25, 25));
}

#[tokio::test]
async fn redock_preserves_neighbor_and_runtime_ids() {
    let dir = tempfile::tempdir().unwrap();
    let (mut app, wid, _) = fixture(&dir).await;
    command(&mut app, wid, "split-vertical").await;
    command(&mut app, wid, "toggle-devtools").await;
    let neighbor = app.windows[&wid].pane_tree.root.leaves()[0].cell_rect;
    let ids = |app: &App| {
        app.buffers
            .iter()
            .map(|(id, b)| (*id, b.active_runtime))
            .collect::<Vec<_>>()
    };
    let before = ids(&app);
    app.engine.clear_calls();
    for _ in 0..2 {
        command(&mut app, wid, "devtools-dock-right").await;
        let panes = app.windows[&wid].pane_tree.root.leaves();
        assert_eq!(panes[0].cell_rect, neighbor);
        assert_eq!(panes[2].cell_rect.cols, 20);
        command(&mut app, wid, "devtools-dock-bottom").await;
        assert_eq!(
            app.windows[&wid].pane_tree.root.leaves()[2].cell_rect.rows,
            12
        );
        command(&mut app, wid, "focus-pane-up").await;
    }
    assert_eq!(ids(&app), before);
    assert!(!app.engine.calls().iter().any(|call| matches!(
        call,
        sunami_core::engine::MockCall::CreateDevTools(_)
            | sunami_core::engine::MockCall::DestroyRuntime { .. }
    )));
}

use sunami_core::engine::MockCall;
use sunami_proto::MouseEventKind::{Down, Drag, Up};
use sunami_proto::{MouseButton, MouseEvent, MouseEventKind};

async fn mouse(app: &mut App, wid: WindowId, kind: MouseEventKind, col: u32, row: u32) {
    app.handle_mouse_input(
        wid,
        MouseEvent {
            kind,
            button: MouseButton::Left,
            x_px: col * 10 + 2,
            y_px: row * 20 + 2,
            modifiers: Default::default(),
            delta_x: 0,
            delta_y: 0,
        },
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn capture_only_the_inspector_divider() {
    let dir = tempfile::tempdir().unwrap();
    let (mut app, wid, id) = fixture(&dir).await;
    app.resize_window(wid, 100, 101, 10, 20, 1.0).await.unwrap();
    command(&mut app, wid, "toggle-devtools").await;
    let tree = &mut app.windows.get_mut(&wid).unwrap().pane_tree;
    assert!(tree.compute_layout(100, 101, 10, 20, 0).is_empty());
    app.engine.clear_calls();
    mouse(&mut app, wid, Down, 10, 60).await;
    for (row, expected) in [(30, 70), (0, 85), (110, 15)] {
        mouse(&mut app, wid, Drag, 10, row).await;
        assert_eq!(
            app.windows[&wid].pane_tree.root.leaves()[1].cell_rect.rows,
            expected
        );
    }
    mouse(&mut app, wid, Up, 10, 110).await;
    assert!(
        !app.engine
            .calls()
            .iter()
            .any(|c| matches!(c, MockCall::SendInput { .. }))
    );
    command(&mut app, wid, "devtools-dock-right").await;
    let tree = &mut app.windows.get_mut(&wid).unwrap().pane_tree;
    assert!(tree.compute_layout(100, 101, 10, 20, 0).is_empty());
    mouse(&mut app, wid, Down, 85, 10).await;
    for (col, expected) in [(70, 30), (120, 15), (0, 85)] {
        mouse(&mut app, wid, Drag, col, 10).await;
        assert_eq!(
            app.windows[&wid].pane_tree.root.leaves()[1].cell_rect.cols,
            expected
        );
    }
    app.focus_window(wid, false).await.unwrap();
    app.focus_window(wid, true).await.unwrap();
    mouse(&mut app, wid, Drag, 70, 10).await;
    assert_eq!(
        app.windows[&wid].pane_tree.root.leaves()[1].cell_rect.cols,
        85
    );
    app.engine.clear_calls();
    mouse(&mut app, wid, Down, 5, 10).await;
    mouse(&mut app, wid, Drag, 90, 10).await;
    assert_eq!(
        app.engine
            .calls()
            .iter()
            .filter(|c| matches!(c,MockCall::SendInput{buffer_id,..} if *buffer_id==id))
            .count(),
        2
    );
    assert_eq!(
        app.windows[&wid].pane_tree.root.leaves()[1].cell_rect.cols,
        85
    );
}

#[tokio::test]
async fn saved_dock_excludes_transient_state() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("devtools.json");
    let (mut app, wid, _) = fixture(&dir).await;
    app.resize_window(wid, 100, 51, 10, 20, 1.0).await.unwrap();
    command(&mut app, wid, "toggle-devtools").await;
    command(&mut app, wid, "devtools-dock-right").await;
    mouse(&mut app, wid, Down, 60, 4).await;
    mouse(&mut app, wid, Drag, 70, 4).await;
    mouse(&mut app, wid, Up, 70, 4).await;
    let saved = std::fs::read(&path).unwrap();
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&saved).unwrap(),
        serde_json::json!({"side":"right","fraction":0.3})
    );
    mouse(&mut app, wid, Down, 70, 4).await;
    mouse(&mut app, wid, Drag, 20, 4).await;
    app.focus_window(wid, false).await.unwrap();
    app.resize_window(wid, 50, 51, 10, 20, 1.0).await.unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), saved);
    command(&mut app, wid, "toggle-devtools").await;
    command(&mut app, wid, "toggle-devtools").await;
    assert_eq!(
        app.windows[&wid].pane_tree.focused_leaf().cell_rect.cols,
        15
    );
    drop(app);
    let (mut app, wid, _) = fixture(&dir).await;
    command(&mut app, wid, "toggle-devtools").await;
    assert_eq!(
        app.windows[&wid].pane_tree.focused_leaf().cell_rect.cols,
        30
    );
    command(&mut app, wid, "devtools-dock-bottom").await;
    assert_eq!(app.windows[&wid].pane_tree.focused_leaf().cell_rect.rows, 9);
}

#[tokio::test]
async fn invalid_preferences_are_nonfatal() {
    for invalid in ["broken", r#"{"side":"right","fraction":1.1}"#] {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("devtools.json"), invalid).unwrap();
        let (mut app, wid, _) = fixture(&dir).await;
        command(&mut app, wid, "toggle-devtools").await;
        assert_eq!(
            app.windows[&wid].pane_tree.focused_leaf().cell_rect.rows,
            12
        );
        std::fs::create_dir(dir.path().join("devtools.json.tmp")).unwrap();
        command(&mut app, wid, "devtools-dock-right").await;
        assert!(
            app.windows[&wid]
                .echo_message
                .as_ref()
                .unwrap()
                .contains("save")
        );
        assert_eq!(
            app.windows[&wid].pane_tree.focused_leaf().cell_rect.cols,
            40
        );
    }
}
