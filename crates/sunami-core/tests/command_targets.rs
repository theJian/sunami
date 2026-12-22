use std::sync::Arc;

use sunami_core::{
    app::{AppEffect, BrowserApp},
    engine::MockEngineAdapter,
    pane::PaneTarget,
    storage::SqliteStore,
};
use sunami_proto::{
    BufferId, KeyCode, KeyEvent, KeyEventKind, Modifiers, StorageContext, WindowId,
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

async fn attach(app: &mut App, profile: &str) -> WindowId {
    app.attach_window(
        80,
        30,
        10,
        20,
        1.0,
        vec![format!("https://{profile}.test/")],
        StorageContext::Profile {
            name: profile.into(),
        },
        None,
        true,
    )
    .await
    .unwrap()
    .0
}

fn focused(app: &App, wid: WindowId) -> BufferId {
    let PaneTarget::WebBuffer(id) = app.windows[&wid].pane_tree.focused_leaf().target else {
        panic!("expected web buffer in {wid:?}");
    };
    id
}

fn assert_rendered(effects: &[AppEffect], wid: WindowId) {
    assert!(
        effects
            .iter()
            .any(|e| matches!(e, AppEffect::RenderWindow(id) if *id == wid))
    );
}

async fn press(app: &mut App, wid: WindowId, keys: &str) -> Vec<AppEffect> {
    let mut effects = Vec::new();
    for key in sunami_core::keymap::parse_key_sequence(keys).unwrap() {
        let event = KeyEvent {
            code: key.code,
            modifiers: Modifiers {
                ctrl: key.modifiers.ctrl,
                alt: key.modifiers.alt,
                shift: key.modifiers.shift,
                meta: key.modifiers.meta,
            },
            kind: KeyEventKind::Press,
            text: None,
        };
        effects.extend(app.handle_key_input(wid, event).await.unwrap());
    }
    effects
}

#[tokio::test]
async fn internal_commands_follow_the_selected_buffer_or_history_row() {
    let root = tempfile::tempdir().unwrap();
    let mut app = app(&root);
    let wid = attach(&mut app, "work").await;
    let id = focused(&app, wid);
    let header = press(&mut app, wid, "B y D s").await;
    assert!(!header.iter().any(|e| matches!(e, AppEffect::ClipboardCopy { .. })));
    assert!(app.buffers[&id].active_runtime.is_some());

    let buffer = press(&mut app, wid, "G y s").await;
    assert!(buffer.iter().any(|e| matches!(
        e, AppEffect::ClipboardCopy { text, .. } if text == "https://work.test/"
    )));
    assert!(app.buffers[&id].active_runtime.is_none());
    press(&mut app, wid, "s").await;
    assert_eq!(focused(&app, wid), id);

    app.buffers.get_mut(&id).unwrap().history.visit("https://other.test/", "Other", 2);
    app.run_named_command(Some(wid), None, "history-tree", &[]).await.unwrap();
    let history = press(&mut app, wid, "G y").await;
    assert!(history.iter().any(|e| matches!(
        e, AppEffect::ClipboardCopy { text, .. } if text == "https://other.test/"
    )));
}

#[tokio::test]
async fn lowercase_d_neither_prompts_nor_deletes_the_current_buffer() {
    for confirm in [true, false] {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(
            root.path().join("config.toml"),
            format!("[general]\nconfirm_delete_buffer = {confirm}"),
        )
        .unwrap();
        let mut app = app(&root);
        let wid = attach(&mut app, "work").await;
        let original = focused(&app, wid);
        press(&mut app, wid, "d").await;
        assert!(app.windows[&wid].prompt.is_none());
        assert_eq!(focused(&app, wid), original);
        assert!(app.buffers.contains_key(&original));

        press(&mut app, wid, "B G d").await;
        assert!(app.windows[&wid].prompt.is_none());
        assert!(app.buffers.contains_key(&original));
    }
}

#[tokio::test]
async fn single_key_delete_defaults_to_cancel_and_keeps_the_live_page() {
    let root = tempfile::tempdir().unwrap();
    let mut app = app(&root);
    let wid = attach(&mut app, "work").await;
    let id = focused(&app, wid);
    let buf = app.buffers.get_mut(&id).unwrap();
    buf.title = "Draft".into();
    buf.url = "https://work.test:8443/edit?draft=123#body".into();
    buf.is_pinned = true;
    let runtime = buf.active_runtime.unwrap();

    for cancel in ["Enter", "n", "N", "Esc", "C-g", "Down Enter", "M-o C-y Enter"] {
        assert_rendered(&press(&mut app, wid, "D").await, wid);
        let snapshot = app.snapshot_for_window(wid).unwrap();
        assert_eq!(snapshot.panes[0].visible_rows, snapshot.rows - 2);
        let prompt = snapshot.prompt.unwrap();
        assert_eq!(prompt.prompt_label, "Delete buffer? [pinned] work.test (y or n)");
        assert_eq!(prompt.rows, 1);
        assert_eq!(prompt.cursor_pos, None);
        assert!(prompt.candidates.is_empty());
        app.handle_text_input(wid, "y".into()).await.unwrap();
        assert!(app.windows[&wid].prompt.as_ref().unwrap().input.is_empty());
        press(&mut app, wid, cancel).await;
        assert!(app.windows[&wid].prompt.is_none(), "{cancel}");
        assert_eq!(app.buffers[&id].active_runtime, Some(runtime));
        assert!(app.closed_stack.is_empty());
    }
}

#[tokio::test]
async fn confirmation_deletes_the_original_buffer_and_updates_all_windows() {
    for confirm in ["y", "Y"] {
        let root = tempfile::tempdir().unwrap();
        let mut app = app(&root);
        let wid = attach(&mut app, "home").await;
        let original = focused(&app, wid);
        let other = attach(&mut app, "work").await;
        let replacement = focused(&app, other);
        press(&mut app, wid, "D").await;
        assert!(app.buffers.contains_key(&original));
        app.focus_buffer_in_window(wid, replacement).await.unwrap();
        let effects = press(&mut app, wid, confirm).await;
        assert!(!app.buffers.contains_key(&original), "{confirm}");
        assert_eq!(focused(&app, wid), replacement);
        assert!(app.windows[&wid].prompt.is_none());
        assert_rendered(&effects, other);
        assert!(effects.iter().any(|e| matches!(e, AppEffect::SaveSession)));
    }
}

#[tokio::test]
async fn delete_confirmation_warns_about_ephemeral_buffers() {
    for context in [
        StorageContext::Private {
            id: "private".into(),
        },
        StorageContext::Ssh {
            host: "host".into(),
            session_id: "session".into(),
        },
    ] {
        let root = tempfile::tempdir().unwrap();
        let mut app = app(&root);
        let (wid, _) = app
            .attach_window(80, 30, 10, 20, 1.0, vec![], context.clone(), None, true)
            .await
            .unwrap();
        press(&mut app, wid, "D").await;
        let label = &app.windows[&wid].prompt.as_ref().unwrap().prompt_label;
        assert!(label.contains(&context.badge()));
        assert!(label.contains("Cannot reopen"));
        press(&mut app, wid, "y").await;
        assert!(app.buffers.is_empty());
        assert!(app.closed_stack.is_empty());
    }
}

#[tokio::test]
async fn deliberate_and_opted_out_deletes_are_immediate() {
    for (config, keys) in [
        ("[general]\nconfirm_delete_buffer = false", "D"),
        ("[keymap]\nscheme = \"emacs\"", "C-x k"),
        ("", "B j j D"),
        ("", "b M-o Down Enter"),
        ("", ":"),
    ] {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("config.toml"), config).unwrap();
        let mut app = app(&root);
        let wid = attach(&mut app, "work").await;
        press(&mut app, wid, keys).await;
        if keys == ":" {
            app.handle_text_input(wid, "delete-current-buffer".into())
                .await
                .unwrap();
            press(&mut app, wid, "Enter").await;
        }
        assert!(app.windows[&wid].prompt.is_none(), "{keys}");
        assert!(app.buffers.is_empty(), "{keys}");
    }
}

#[tokio::test]
async fn foreground_open_and_prompt_submission_keep_the_calling_window_and_profile() {
    let root = tempfile::tempdir().unwrap();
    let mut app = app(&root);
    let first = attach(&mut app, "home").await;
    let second = attach(&mut app, "work").await;
    let original = focused(&app, first);
    for url in ["https://direct.test/", "https://prompt.test/"] {
        let via_prompt = url.contains("prompt");
        let args = if via_prompt { vec![] } else { vec![url.into()] };
        let (ok, msg, _, mut effects) = app
            .run_named_command(Some(second), None, "set-url-new-buffer", &args)
            .await
            .unwrap();
        assert!(ok, "{msg}");
        if via_prompt {
            app.handle_text_input(second, url.into()).await.unwrap();
            effects = app
                .handle_key_input(
                    second,
                    KeyEvent {
                        code: KeyCode::Enter,
                        modifiers: Modifiers::none(),
                        kind: KeyEventKind::Press,
                        text: None,
                    },
                )
                .await
                .unwrap();
        }
        assert_rendered(&effects, first);
        assert_rendered(&effects, second);
        assert_eq!(focused(&app, first), original);
        let opened = &app.buffers[&focused(&app, second)];
        assert_eq!(opened.url, url);
        assert_eq!(opened.context.profile_id(), Some("work"));
    }
}

#[tokio::test]
async fn explicit_delete_handles_background_and_visible_buffers_and_rejects_bad_targets() {
    let root = tempfile::tempdir().unwrap();
    let mut app = app(&root);
    let first = attach(&mut app, "home").await;
    let home = focused(&app, first);
    let (created, _) = app
        .open_urls(
            vec!["https://background.test/".into()],
            StorageContext::Profile {
                name: "work".into(),
            },
            true,
        )
        .await
        .unwrap();
    let background = created[0];
    let second = attach(&mut app, "work").await;
    let work = focused(&app, second);

    for (caller, buffer, command) in [
        (None, None, "delete-current-buffer"),
        (None, Some(BufferId(999)), "delete-current-buffer"),
        (Some(WindowId(999)), Some(home), "delete-current-buffer"),
        (None, Some(work), "split-vertical"),
        (None, Some(background), "reload-current-buffer"),
        (Some(first), Some(work), "follow-hint"),
        (None, Some(background), "follow-hint"),
    ] {
        let (ok, _, _, effects) = app
            .run_named_command(caller, buffer, command, &[])
            .await
            .unwrap();
        assert!(!ok, "{command}");
        assert!(effects.is_empty());
        assert_eq!(focused(&app, first), home);
        assert_eq!(focused(&app, second), work);
        assert_eq!(app.buffers.len(), 3);
    }

    let (ok, msg, _, _) = app
        .run_named_command(None, Some(background), "delete-current-buffer", &[])
        .await
        .unwrap();
    assert!(ok, "{msg}");
    assert_eq!(
        app.buffers.keys().copied().collect::<Vec<_>>(),
        [home, work]
    );
    assert_eq!(focused(&app, first), home);
    assert_eq!(focused(&app, second), work);

    let (ok, msg, _, effects) = app
        .run_named_command(Some(first), Some(work), "delete-current-buffer", &[])
        .await
        .unwrap();
    assert!(ok, "{msg}");
    assert_rendered(&effects, second);
    assert_eq!(focused(&app, first), home);
    assert!(matches!(
        app.windows[&second].pane_tree.focused_leaf().target,
        PaneTarget::InternalBuffer(_)
    ));
    assert!(!app.buffers.contains_key(&work));
}

#[tokio::test]
async fn foreground_popup_uses_the_current_viewer_of_a_shared_buffer() {
    let root = tempfile::tempdir().unwrap();
    let mut app = app(&root);
    let first = attach(&mut app, "home").await;
    let shared = focused(&app, first);
    let second = attach(&mut app, "work").await;
    app.focus_buffer_in_window(second, shared).await.unwrap();
    let parent = &app.buffers[&shared];
    let event = sunami_proto::EngineEvent::OpenPopupRequested {
        parent_buffer_id: shared,
        runtime_gen: parent.active_runtime.unwrap(),
        url: "https://popup.test/".into(),
        disposition: "new-window".into(),
        partition: parent.context.partition_name(),
        popup_id: None,
    };
    app.handle_engine_event(event).await.unwrap();
    assert_eq!(focused(&app, first), shared);
    let opened = &app.buffers[&focused(&app, second)];
    assert_eq!(opened.url, "https://popup.test/");
    assert_eq!(opened.context.profile_id(), Some("home"));
}

#[tokio::test]
async fn hint_typeahead_belongs_only_to_the_original_document_and_focus() {
    use sunami_core::engine::MockCall;
    use sunami_proto::{EngineEvent, HintItem};
    let root = tempfile::tempdir().unwrap();
    let mut app = app(&root);
    let wid = attach(&mut app, "home").await;
    let id = focused(&app, wid);
    for action in ["reload", "blur", "stay"] {
        app.engine.clear_calls();
        let (_, _, _, effects) = app
            .run_named_command(Some(wid), None, "follow-hint", &[])
            .await
            .unwrap();
        let query = effects
            .into_iter()
            .find_map(|effect| match effect {
                AppEffect::QueryHints(q) => Some(q),
                _ => None,
            })
            .unwrap();
        app.handle_text_input(wid, "a".into()).await.unwrap();
        if action == "reload" {
            app.handle_engine_event(EngineEvent::NavigationCommitted {
                buffer_id: id,
                runtime_gen: query.generation,
                url: app.buffers[&id].url.clone(),
                is_in_page: false,
            })
            .await
            .unwrap();
        } else if action == "blur" {
            app.focus_window(wid, false).await.unwrap();
            app.focus_window(wid, true).await.unwrap();
        }
        let item = HintItem {
            hint_id: 77,
            code: "a".into(),
            text: "Link".into(),
            url: "https://next.test/".into(),
            tag: "a".into(),
            rect: Default::default(),
        };
        app.finish_hint_query(query, Ok(vec![item])).await.unwrap();
        assert!(app.windows[&wid].prompt.is_none());
        let clicked = app
            .engine
            .calls()
            .iter()
            .any(|call| matches!(call, MockCall::ClickHint { hint_id: 77, .. }));
        assert_eq!(clicked, action == "stay", "{action}");
    }
}

#[tokio::test]
async fn unqualified_cli_delete_keeps_single_window_behavior() {
    let root = tempfile::tempdir().unwrap();
    let mut app = app(&root);
    attach(&mut app, "work").await;
    let (ok, msg, _, _) = app
        .run_named_command(None, None, "delete-current-buffer", &[])
        .await
        .unwrap();
    assert!(ok, "{msg}");
    assert!(app.buffers.is_empty());
}

#[tokio::test]
async fn copy_selection_handles_empty_live_and_unfocused_targets_and_vi_yank_chords() {
    let root = tempfile::tempdir().unwrap();
    let mut app = app(&root);
    let first = attach(&mut app, "home").await;
    let home = focused(&app, first);
    app.buffers.get_mut(&home).unwrap().title = "Home Page".into();

    let (created, _) = app
        .open_urls(
            vec!["https://background.test/".into()],
            StorageContext::Profile {
                name: "work".into(),
            },
            true,
        )
        .await
        .unwrap();
    let background = created[0];
    let second = attach(&mut app, "work").await;
    let work = focused(&app, second);

    // Empty selection does not emit a clipboard copy effect.
    let (ok, msg, _, effects) = app
        .run_named_command(Some(first), None, "copy-selection", &[])
        .await
        .unwrap();
    assert!(ok, "{msg}");
    assert_eq!(msg, "No text selected");
    assert!(!effects
        .iter()
        .any(|e| matches!(e, AppEffect::ClipboardCopy { .. })));

    // Non-empty selection (even with leading blank lines) copies exact text and echoes preview.
    let selected = "\n  alpha\nbeta";
    app.engine.set_selection(home, selected);
    let (ok, msg, _, effects) = app
        .run_named_command(Some(first), None, "copy-selection", &[])
        .await
        .unwrap();
    assert!(ok, "{msg}");
    assert_eq!(msg, "Copied:   alpha");
    assert!(effects.iter().any(|e| matches!(
        e,
        AppEffect::ClipboardCopy { window_id, text, .. }
            if *window_id == first && text == selected
    )));

    // Vi chords: yy -> copy-selection, yu -> copy-url, yt -> copy-title.
    let press_char = |ch| KeyEvent {
        code: KeyCode::Char(ch),
        modifiers: Modifiers::none(),
        kind: KeyEventKind::Press,
        text: None,
    };
    for (second_key, expected_text) in [
        ('y', selected),
        ('u', "https://home.test/"),
        ('t', "Home Page"),
    ] {
        let prefix_effects = app
            .handle_key_input(first, press_char('y'))
            .await
            .unwrap();
        assert!(!prefix_effects
            .iter()
            .any(|e| matches!(e, AppEffect::ClipboardCopy { .. })));
        let chord_effects = app
            .handle_key_input(first, press_char(second_key))
            .await
            .unwrap();
        assert!(chord_effects.iter().any(|e| matches!(
            e,
            AppEffect::ClipboardCopy { window_id, text, .. }
                if *window_id == first && text == expected_text
        )));
    }

    // Unfocused or non-live targets fail cleanly without clipboard side effects.
    for (caller, target_buf) in [(Some(first), Some(work)), (None, Some(background))] {
        let (ok, _, _, effects) = app
            .run_named_command(caller, target_buf, "copy-selection", &[])
            .await
            .unwrap();
        assert!(!ok);
        assert!(effects.is_empty());
    }
}
