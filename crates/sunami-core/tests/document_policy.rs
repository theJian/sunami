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

#[tokio::test]
async fn restoring_a_matching_document_preserves_only_manual_choices() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("config.toml"),
        r#"
        [[auto_mode]]
        match = "*/rule"
        enable = ["no-script-mode"]
        disable = ["blocker-mode"]
        "#,
    )
    .unwrap();
    let mut app = new_app(&dir);
    let url = "https://example.test/rule";
    let (wid, id) = attach(&mut app, "home", vec![url.into()]).await;
    let rules = app.engine.state.lock().unwrap().document_rules.clone();
    let policy = rules.policy_for(url);
    assert_eq!(policy.no_script, Some(true));
    assert_eq!(policy.blocker, Some(false));
    let commit = |url: &str, is_in_page| EngineEvent::NavigationCommitted {
        buffer_id: id,
        runtime_gen: RuntimeGen(1),
        url: url.into(),
        is_in_page,
    };
    app.handle_engine_event(commit(&format!("{url}#initial"), false))
        .await
        .unwrap();
    assert!(app.buffers[&id].has_mode("no-script-mode"));
    assert!(!app.buffers[&id].has_mode("blocker-mode"));
    app.run_named_command(Some(wid), None, "toggle-dark-mode", &[])
        .await
        .unwrap();
    app.engine.clear_calls();
    app.handle_engine_event(commit(&format!("{url}#fragment"), true))
        .await
        .unwrap();
    assert!(app.engine.calls().is_empty());
    assert!(app.buffers[&id].has_mode("no-script-mode"));
    app.save_session_now().unwrap();

    let mut restored = new_app(&dir);
    let (_, restored_id) = attach(&mut restored, "home", vec![]).await;
    assert_eq!(id, restored_id);
    restored
        .handle_engine_event(commit(url, false))
        .await
        .unwrap();
    assert!(restored.buffers[&id].has_mode("no-script-mode"));
    restored
        .handle_engine_event(commit("https://example.test/other", false))
        .await
        .unwrap();
    let buffer = &restored.buffers[&id];
    assert!(!buffer.has_mode("no-script-mode"));
    assert!(buffer.has_mode("blocker-mode"));
    assert!(buffer.has_mode("dark-mode"));
}

#[tokio::test]
async fn unsupported_modes_cannot_claim_success_or_change_the_session() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = new_app(&dir);
    let (wid, id) = attach(&mut app, "home", vec!["https://example.test".into()]).await;
    let initial = app.buffers[&id].base_modes.clone();
    app.engine.clear_calls();
    let (ok, msg, _, _) = app
        .run_named_command(Some(wid), None, "toggle-mode", &["proxy-mode".into()])
        .await
        .unwrap();
    assert!(!ok && msg.contains("proxy-mode"));
    assert_eq!(app.buffers[&id].modes, initial);
    assert_eq!(app.session_snapshot().buffers[0].modes, initial);
    assert!(app.engine.calls().is_empty());
}

#[tokio::test]
async fn devtools_requires_the_exact_profile_buffer_and_runtime() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = new_app(&dir);
    let url = "https://shared.test/";
    let (_, home) = attach(&mut app, "home", vec![url.into()]).await;
    let (wid, work) = attach(&mut app, "work", vec![url.into()]).await;
    let target = |buffer_id, generation, name: &str| DevToolsTarget {
        buffer_id,
        runtime_gen: RuntimeGen(generation),
        id: name.into(),
        title: name.into(),
        url: url.into(),
        web_socket_debugger_url: None,
        devtools_frontend_url: Some(format!("devtools://devtools/{name}")),
    };
    app.engine.state.lock().unwrap().devtools_targets =
        vec![target(home, 1, "home"), target(work, 2, "stale")];
    let (_, msg, _, _) = app
        .run_named_command(Some(wid), None, "toggle-devtools", &[])
        .await
        .unwrap();
    assert!(msg.contains("No DevTools target"));
    assert_eq!(app.buffers.len(), 2);
    app.engine
        .state
        .lock()
        .unwrap()
        .devtools_targets
        .push(target(work, 1, "work"));
    app.run_named_command(Some(wid), None, "toggle-devtools", &[])
        .await
        .unwrap();
    let dev = app.buffers.values().find(|b| b.is_devtools).unwrap();
    assert!(app.engine.calls().iter().any(|c| matches!(c,
        sunami_core::engine::MockCall::CreateDevTools(spec)
            if spec.target_id == work && spec.target_gen == RuntimeGen(1) && spec.buffer_id == dev.id
    )));
    assert!(dev.modes.is_empty());
    assert_eq!(dev.context, app.buffers[&work].context);
    let (second, _) = attach(&mut app, "work", vec![url.into()]).await;
    app.focus_buffer_in_window(second, work).await.unwrap();
    let (_, msg, _, _) = app.run_named_command(Some(second), None, "toggle-devtools", &[]).await.unwrap();
    assert!(msg.contains("already inspected"));
    assert_eq!(app.windows[&second].pane_tree.root.leaf_count(), 1);
    assert_eq!(app.windows[&wid].pane_tree.root.leaf_count(), 2);
    app.run_named_command(Some(wid), None, "toggle-devtools", &[]).await.unwrap();
    assert_eq!(app.windows[&wid].last_focused_web_buffer, Some(work));
    assert_eq!(app.windows[&wid].pane_tree.root.leaf_count(), 1);
}
