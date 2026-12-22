pub mod app;
pub mod buffer;
pub mod command;
pub mod config;
pub mod engine;
pub mod fuzzy;
pub mod history;
pub mod internal_buffers;
pub mod keymap;
pub mod modes;
pub mod pane;
pub mod prompt;
pub mod session;
pub mod storage;

#[cfg(test)]
mod tests {
    use sunami_proto::{
        BufferId, BufferLifecycle, Direction, InputMode, PaneId, RuntimeGen, SplitAxis,
        StorageContext, WindowId,
    };

    use crate::buffer::WebBuffer;
    use crate::history::HistoryTree;
    use crate::pane::{PaneTarget, PaneTree, ViewportOwnershipMap};

    #[test]
    fn buffer_rejects_stale_runtime_generation_events() {
        let mut buf = WebBuffer::new(
            BufferId(1),
            StorageContext::Profile {
                name: "default".to_string(),
            },
            "https://example.com",
            vec![],
            100,
            InputMode::Normal,
        );
        let gen1 = buf.begin_load();
        assert_eq!(gen1, RuntimeGen(1));
        assert!(buf.accept_event(gen1));

        let gen2 = buf.begin_load();
        assert_eq!(gen2, RuntimeGen(2));
        assert!(!buf.accept_event(gen1));
        assert!(buf.accept_event(gen2));

        assert!(!buf.update_load_state(gen1, false, 100));
        assert_eq!(buf.lifecycle, BufferLifecycle::Loading);
        assert!(buf.update_load_state(gen2, true, 75));
        assert!(buf.loading);
        assert_eq!(buf.progress, 75);
        assert!(buf.update_load_state(gen2, false, 0));
        assert!(!buf.loading);
        assert_eq!(buf.progress, 0, "stopping a load is not completion");
        assert_eq!(buf.lifecycle, BufferLifecycle::Live);
        assert!(buf.update_load_state(gen2, true, 8));
        assert!(buf.update_load_state(gen2, false, 100));
        assert_eq!(buf.progress, 100);
        assert_eq!(buf.lifecycle, BufferLifecycle::Live);

        assert!(!buf.mark_crashed(gen1, "old crash"));
        assert_eq!(buf.lifecycle, BufferLifecycle::Live);

        let suspended = buf.suspend();
        assert_eq!(suspended, Some(gen2));
        assert_eq!(buf.lifecycle, BufferLifecycle::Suspended);
        assert!(!buf.accept_event(gen2));
    }

    #[test]
    fn history_tree_preserves_branches_and_renders_marker() {
        let mut h = HistoryTree::new("https://a.test", "Root A", 1);
        let b = h.visit("https://b.test", "Page B", 2);
        let c = h.visit("https://c.test", "Page C", 3);
        assert_eq!(h.current_id(), c);

        // Go back to B and visit D -> creates a branch off B without losing C.
        assert_eq!(h.back().unwrap().id, b);
        let d = h.visit("https://d.test", "Page D", 4);
        assert_eq!(h.current_id(), d);

        assert_eq!(h.back().unwrap().id, b);
        let branches = h.forward_branches();
        assert_eq!(branches.len(), 2);
        assert_eq!(branches[0].url, "https://c.test");
        assert_eq!(branches[1].url, "https://d.test");

        // Forward follows last active child (D).
        assert_eq!(h.forward().unwrap().id, d);

        // Jump back to C and render tree.
        assert_eq!(h.jump_to(c).unwrap().id, c);
        let lines = h.render_tree_lines();
        assert_eq!(lines.len(), 4);
        assert!(lines.iter().any(|(id, text)| *id == c && text.contains('●')));
        assert!(lines.iter().any(|(id, text)| *id == d && text.contains('○')));
    }

    #[test]
    fn pane_tree_splits_focus_and_non_reflowing_prompt_crop() {
        let mut tree = PaneTree::new(PaneId(1), PaneTarget::WebBuffer(BufferId(10)));
        assert!(tree.split(
            SplitAxis::Horizontal,
            PaneId(2),
            PaneTarget::WebBuffer(BufferId(11))
        ));
        assert_eq!(tree.focused_pane, PaneId(2));

        // 101 cols x 41 rows (40 pane rows + 1 status bar), cell 10x20 px, Prompt closed.
        let borders = tree.compute_layout(101, 41, 10, 20, 0);
        assert_eq!(borders.len(), 40); // vertical divider column across 40 rows
        let p1 = tree.root.find_leaf(PaneId(1)).unwrap();
        let p2 = tree.root.find_leaf(PaneId(2)).unwrap();
        assert_eq!(p1.cell_rect.cols, 50);
        assert_eq!(p2.cell_rect.cols, 50);
        assert_eq!(p1.pixel_rect.height, 40 * 20);
        assert_eq!(p1.visible_rows, 40);
        assert_eq!(p1.crop_height_px, 40 * 20);

        // Open 10-row Prompt Buffer -> WebContents full_pixel_rect stays 800px (no reflow),
        // while visible_rows shrinks to 30 and crop_height_px shrinks to 600px!
        let cropped_borders = tree.compute_layout(101, 41, 10, 20, 10);
        assert_eq!(cropped_borders.len(), 30);
        let p1_cropped = tree.root.find_leaf(PaneId(1)).unwrap();
        assert_eq!(p1_cropped.pixel_rect.height, 40 * 20);
        assert_eq!(p1_cropped.visible_rows, 30);
        assert_eq!(p1_cropped.crop_height_px, 30 * 20);
        assert_eq!(tree.pane_at_pixel(499, 599).unwrap().id, PaneId(1));
        assert!(tree.pane_at_pixel(500, 599).is_none()); // Divider.
        assert_eq!(tree.pane_at_pixel(510, 599).unwrap().id, PaneId(2));
        assert!(tree.pane_at_pixel(510, 600).is_none()); // Prompt.
        assert!(tree.pane_at_pixel(1010, 0).is_none()); // Outside both panes.

        // Directional focus moves left from Pane 2 -> Pane 1.
        assert_eq!(tree.focus_direction(Direction::Left), Some(PaneId(1)));
        assert_eq!(tree.focused_pane, PaneId(1));

        // Close Pane 1 leaves Pane 2 as full root.
        assert!(tree.close_focused());
        assert_eq!(tree.focused_pane, PaneId(2));
        assert!(!tree.close_focused()); // Cannot close last remaining pane.
    }

    #[test]
    fn viewport_ownership_transfers_on_focus() {
        let mut ownership = ViewportOwnershipMap::default();
        ownership.set_owner(BufferId(1), WindowId(1), PaneId(1));
        assert!(ownership.is_owner(BufferId(1), WindowId(1), PaneId(1)));

        ownership.set_owner(BufferId(1), WindowId(1), PaneId(2));
        assert!(!ownership.is_owner(BufferId(1), WindowId(1), PaneId(1)));
        assert!(ownership.is_owner(BufferId(1), WindowId(1), PaneId(2)));

        ownership.remove_pane(WindowId(1), PaneId(2));
        assert!(ownership.owner(BufferId(1)).is_none());
    }

    #[test]
    fn fuzzy_ranks_10k_items_within_budget() {
        let items: Vec<(String, String)> = (0..10_000)
            .map(|i| {
                (
                    format!("Page Title Number {i}"),
                    format!("https://example.org/docs/section-{}/item-{i}", i % 50),
                )
            })
            .collect();

        let start = std::time::Instant::now();
        let mut hits = 0usize;
        for (p, s) in &items {
            if crate::fuzzy::fuzzy_score("docs item-42", p, s).is_some() {
                hits += 1;
            }
        }
        let elapsed = start.elapsed();
        assert!(hits > 0);
        // Debug builds still finish well inside comfortable interactive latency.
        assert!(
            elapsed.as_millis() < 200,
            "fuzzy took {:?} in debug",
            elapsed
        );
    }

    #[test]
    fn prompt_hybrid_hints_auto_follow_and_fuzzy_multi_mark() {
        use crate::prompt::{
            PromptActionEntry, PromptActionKind, PromptCandidate, PromptKind, PromptOutcome,
            PromptSession,
        };
        use sunami_proto::{KeyCode, KeyEvent, KeyEventKind, Modifiers};

        let candidates = vec![
            PromptCandidate {
                id: "1".to_string(),
                primary: "GitHub Repository".to_string(),
                secondary: "https://example.com/repo".to_string(),
                source_label: "Hint".to_string(),
                hint_code: Some("a".to_string()),
                payload: serde_json::json!({ "hint_id": 1 }),
            },
            PromptCandidate {
                id: "2".to_string(),
                primary: "Documentation Manual".to_string(),
                secondary: "https://example.com/documentation".to_string(),
                source_label: "Hint".to_string(),
                hint_code: Some("sd".to_string()),
                payload: serde_json::json!({ "hint_id": 2 }),
            },
            PromptCandidate {
                id: "3".to_string(),
                primary: "Source Manual".to_string(),
                secondary: "https://example.com/manual".to_string(),
                source_label: "Hint".to_string(),
                hint_code: Some("sf".to_string()),
                payload: serde_json::json!({ "hint_id": 3 }),
            },
        ];

        // Exact unique hint code triggers auto-follow immediately.
        let mut session = PromptSession::new(
            PromptKind::FollowHint { buffer_id: BufferId(1) },
            "Follow Hint",
            "",
            candidates.clone(),
            PromptActionKind::ClickHint { new_tab: false },
            vec![PromptActionEntry {
                kind: PromptActionKind::CopyUrl,
                label: "Copy URL".to_string(),
            }],
        );
        let outcome = session.insert_text("a");
        match outcome {
            PromptOutcome::Execute { action, targets, .. } => {
                assert_eq!(action, PromptActionKind::ClickHint { new_tab: false });
                assert_eq!(targets.len(), 1);
                assert_eq!(targets[0].id, "1");
            }
            other => panic!("expected auto-follow execute, got {other:?}"),
        }

        // Fuzzy link-text search + Tab multi-marking + M-o alternate action.
        let mut multi = PromptSession::new(
            PromptKind::FollowHint { buffer_id: BufferId(1) },
            "Follow Hint (New Buffer)",
            "",
            candidates,
            PromptActionKind::ClickHint { new_tab: true },
            vec![PromptActionEntry {
                kind: PromptActionKind::CopyUrl,
                label: "Copy URL".to_string(),
            }],
        );
        multi.auto_follow_hints = false;
        let _ = multi.insert_text("Manual");
        let mut matched = multi.matching_hint_ids();
        matched.sort();
        assert_eq!(matched, vec![2, 3]);

        // Mark both filtered candidates with Tab.
        let tab = KeyEvent {
            code: KeyCode::Tab,
            modifiers: Modifiers::none(),
            kind: KeyEventKind::Press,
            text: None,
        };
        multi.handle_key(&tab);
        multi.handle_key(&tab);
        assert_eq!(multi.marked_ids.len(), 2);

        // Open M-o alternate action picker and select Copy URL.
        let alt_o = KeyEvent {
            code: KeyCode::Char('o'),
            modifiers: Modifiers {
                shift: false,
                ctrl: false,
                alt: true,
                meta: false,
            },
            kind: KeyEventKind::Press,
            text: None,
        };
        assert_eq!(multi.to_snapshot().cursor_pos, Some("Manual".len()));
        multi.handle_key(&alt_o);
        assert_eq!(multi.to_snapshot().cursor_pos, None);
        assert_eq!(multi.insert_text("paste"), PromptOutcome::Continue);
        assert_eq!(multi.input, "Manual");

        let enter = KeyEvent {
            code: KeyCode::Enter,
            modifiers: Modifiers::none(),
            kind: KeyEventKind::Press,
            text: None,
        };
        match multi.handle_key(&enter) {
            PromptOutcome::Execute {
                action, targets, ..
            } => {
                assert_eq!(action, PromptActionKind::CopyUrl);
                assert_eq!(targets.len(), 2);
            }
            other => panic!("expected alt-action execute, got {other:?}"),
        }
    }

    #[test]
    fn prompt_action_menu_scrolls_and_clicks_the_visible_action() {
        use crate::prompt::{
            PromptActionEntry, PromptActionKind::*, PromptKind, PromptOutcome, PromptSession,
        };
        use sunami_proto::{MouseButton, MouseEventKind};

        let mut prompt = PromptSession::new(
            PromptKind::SetUrl,
            "Open URL",
            "https://example.com",
            vec![],
            NavigateCurrent,
            vec![
                PromptActionEntry { kind: OpenInSplit, label: "Split".into() },
                PromptActionEntry { kind: OpenNewPrivateBuffer, label: "Private".into() },
                PromptActionEntry { kind: CopyUrl, label: "Copy".into() },
            ],
        );
        prompt.max_rows = 4;
        prompt.alt_actions_active = true;
        prompt.scroll_rows(2);

        let snap = prompt.to_snapshot();
        assert_eq!(snap.rows, 3);
        assert_eq!(snap.candidates.len(), 2);
        assert_eq!(snap.candidates[0].primary, "Private");
        assert!(!snap.candidates[0].selected);
        assert_eq!(snap.candidates[1].primary, "Copy");
        assert!(snap.candidates[1].selected);
        prompt.mouse_on_row(0, MouseEventKind::Down, MouseButton::Left);
        assert!(matches!(
            prompt.mouse_on_row(0, MouseEventKind::Up, MouseButton::Left),
            Some(PromptOutcome::Execute { action: OpenNewPrivateBuffer, .. })
        ));
    }

    #[test]
    fn keymap_precedence_and_auto_mode_rules() {
        use crate::keymap::{KeyStroke, KeymapManager, KeymapScheme, ResolveResult};
        use crate::modes::{AutoModeMatcher, CompiledAutoModeRule};
        use sunami_proto::{KeyCode, KeyEvent, KeyEventKind, Modifiers};

        let mut km = KeymapManager::new(KeymapScheme::Vi);
        let c_w = KeyStroke::from_event(&KeyEvent {
            code: KeyCode::Char('w'),
            modifiers: Modifiers {
                ctrl: true,
                ..Modifiers::none()
            },
            kind: KeyEventKind::Press,
            text: None,
        });
        let v = KeyStroke::from_event(&KeyEvent {
            code: KeyCode::Char('v'),
            modifiers: Modifiers::none(),
            kind: KeyEventKind::Press,
            text: None,
        });
        assert_eq!(
            km.resolve(InputMode::Normal, false, &[c_w.clone()]),
            ResolveResult::Prefix
        );
        assert_eq!(
            km.resolve(InputMode::Normal, false, &[c_w, v]),
            ResolveResult::Exact("split-vertical".to_string())
        );

        // Insert mode ignores Normal bindings except Esc.
        let j = KeyStroke::from_event(&KeyEvent {
            code: KeyCode::Char('j'),
            modifiers: Modifiers::none(),
            kind: KeyEventKind::Press,
            text: None,
        });
        assert_eq!(
            km.resolve(InputMode::Insert, false, &[j.clone()]),
            ResolveResult::Unbound
        );
        assert_eq!(
            km.resolve(InputMode::Normal, true, &[j]),
            ResolveResult::Exact("internal-next-line".to_string())
        );

        // Emacs scheme binds C-x 3 -> split-vertical.
        km.scheme = KeymapScheme::Emacs;
        let c_x = KeyStroke::from_event(&KeyEvent {
            code: KeyCode::Char('x'),
            modifiers: Modifiers {
                ctrl: true,
                ..Modifiers::none()
            },
            kind: KeyEventKind::Press,
            text: None,
        });
        let three = KeyStroke::from_event(&KeyEvent {
            code: KeyCode::Char('3'),
            modifiers: Modifiers::none(),
            kind: KeyEventKind::Press,
            text: None,
        });
        assert_eq!(
            km.resolve(InputMode::Normal, false, &[c_x, three]),
            ResolveResult::Exact("split-vertical".to_string())
        );

        // AutoModeMatcher tests.
        let rules = vec![
            CompiledAutoModeRule::compile(
                "*://news.ycombinator.com/*",
                false,
                vec!["dark-mode".to_string()],
                vec![],
            )
            .unwrap(),
            CompiledAutoModeRule::compile(
                "*://localhost:*/*",
                false,
                vec![],
                vec!["blocker-mode".to_string()],
            )
            .unwrap(),
        ];
        let matcher = AutoModeMatcher::new(rules);
        let defaults = vec!["blocker-mode".to_string()];

        let (en_hn, dis_hn) = matcher.evaluate("https://news.ycombinator.com/news", &defaults);
        assert_eq!(en_hn, vec!["blocker-mode", "dark-mode"]);
        assert!(dis_hn.is_empty());

        let (en_loc, dis_loc) = matcher.evaluate("http://localhost:3000/app", &defaults);
        assert!(en_loc.is_empty());
        assert_eq!(dis_loc, vec!["blocker-mode"]);
    }

    #[test]
    fn auto_mode_reenables_defaults_in_rule_order() {
        use crate::modes::{AutoModeMatcher, CompiledAutoModeRule};

        let rule = |enable: &str, disable: &str| {
            CompiledAutoModeRule::compile("*", false, vec![enable.into()], vec![disable.into()])
                .unwrap()
        };
        let matcher = AutoModeMatcher::new(vec![
            rule("no-script-mode", "blocker-mode"),
            rule("blocker-mode", "reader-mode"),
            rule("no-script-mode", "no-script-mode"),
        ]);
        let url = "https://example.com/";
        let (enable, disable) = matcher.matching_diffs(url);
        assert_eq!(enable, ["blocker-mode"]);
        assert_eq!(disable, ["reader-mode", "no-script-mode"]);

        let defaults = ["blocker-mode", "dark-mode", "reader-mode"].map(String::from);
        let (desired, disabled) = matcher.evaluate(url, &defaults);
        assert_eq!(desired, ["dark-mode", "blocker-mode"]);
        assert_eq!(disabled, ["reader-mode"]);
    }

    #[tokio::test]
    async fn adopted_popup_close_removes_only_its_generation() {
        use crate::{app::BrowserApp, engine::MockEngineAdapter, storage::SqliteStore};
        use std::sync::Arc;
        use sunami_proto::EngineEvent;

        let dir = tempfile::tempdir().unwrap();
        let ctx = StorageContext::Private { id: "signin".into() };
        let mut app = BrowserApp::new(Arc::new(MockEngineAdapter::new()), dir.path().into(),
            dir.path().into(), SqliteStore::open_in_memory().unwrap()).unwrap();
        let (wid, _) = app.attach_window(80, 24, 8, 16, 1.0, vec![], ctx.clone(), None, true).await.unwrap();
        let parent = app.windows[&wid].last_focused_web_buffer.unwrap();
        app.handle_engine_event(EngineEvent::OpenPopupRequested { popup_id: Some(42),
            parent_buffer_id: parent, runtime_gen: app.buffers[&parent].active_runtime.unwrap(),
            url: "https://signin.test".into(), disposition: "foreground-tab".into(),
            partition: ctx.partition_name() }).await.unwrap();
        let child = app.windows[&wid].last_focused_web_buffer.unwrap();
        assert_ne!(child, parent);
        assert_eq!(app.buffers[&child].context, ctx);
        for generation in [0, 1] {
            app.handle_engine_event(EngineEvent::PopupClosed { buffer_id: child, runtime_gen: RuntimeGen(generation) })
                .await.unwrap();
            assert_eq!(app.buffers.contains_key(&child), generation == 0);
        }
        assert!(app.buffers.contains_key(&parent));
    }

    #[tokio::test]
    async fn overlapping_prompts_keep_the_first_request_until_answered() {
        use crate::{app::BrowserApp, engine::{MockCall, MockEngineAdapter}, prompt::PromptKind, storage::SqliteStore};
        use std::sync::Arc;
        use sunami_proto::{EngineEvent, KeyCode, KeyEvent, KeyEventKind, Modifiers};
        let dir = tempfile::tempdir().unwrap();
        let mock = Arc::new(MockEngineAdapter::new());
        let mut app = BrowserApp::new(mock.clone(), dir.path().into(), dir.path().into(),
            SqliteStore::open_in_memory().unwrap()).unwrap();
        let (wid, _) = app.attach_window(80, 24, 8, 16, 1.0, vec![],
            StorageContext::Private { id: "queue".into() }, None, true).await.unwrap();
        let bid = app.windows[&wid].last_focused_web_buffer.unwrap();
        let generation = app.buffers[&bid].active_runtime.unwrap();
        let dialog = |id| EngineEvent::DialogRequested { req_id: id, buffer_id: bid, runtime_gen: generation,
            kind: sunami_proto::JsDialogKind::Confirm, message: "Confirm".into(), default_text: None };
        app.handle_engine_event(dialog(1)).await.unwrap();
        app.handle_engine_event(dialog(2)).await.unwrap();
        assert!(matches!(app.windows[&wid].prompt.as_ref().unwrap().kind, PromptKind::JsDialogPrompt { req_id: 1, .. }));
        app.handle_key_input(wid, KeyEvent { code: KeyCode::Escape, kind: KeyEventKind::Press,
            modifiers: Modifiers::none(), text: None }).await.unwrap();
        assert!(matches!(app.windows[&wid].prompt.as_ref().unwrap().kind, PromptKind::JsDialogPrompt { req_id: 2, .. }));
        app.handle_engine_event(dialog(3)).await.unwrap();
        app.handle_engine_event(EngineEvent::NavigationCommitted { buffer_id: bid, runtime_gen: generation,
            url: "https://new.test".into(), is_in_page: false }).await.unwrap();
        assert!(app.windows[&wid].prompt.is_none());
        app.handle_engine_event(dialog(4)).await.unwrap();
        app.detach_window(wid).await.unwrap();
        let answers: Vec<_> = mock.calls().into_iter().filter_map(|c| match c {
            MockCall::RespondDialog { req_id, accept, .. } => Some((req_id, accept)), _ => None,
        }).collect();
        assert_eq!(answers, vec![(1, false), (2, false), (3, false), (4, false)]);
    }

    #[tokio::test]
    async fn private_download_row_routes_actions_without_persisting_history() {
        use crate::app::{AppEffect, BrowserApp};
        use crate::{engine::{MockEngineAdapter, MockCall}, storage::SqliteStore};
        use std::sync::Arc;
        use sunami_proto::{EngineEvent, DownloadAction, DownloadState};
        let dir = tempfile::tempdir().unwrap();
        let mock = Arc::new(MockEngineAdapter::new());
        let mut app = BrowserApp::new(mock.clone(), dir.path().into(), dir.path().into(),
            SqliteStore::open_in_memory().unwrap()).unwrap();
        let (wid, _) = app.attach_window(80, 24, 8, 16, 1.0, vec![],
            StorageContext::Private { id: "download".into() }, None, true).await.unwrap();
        let bid = app.windows[&wid].last_focused_web_buffer.unwrap();
        app.handle_engine_event(EngineEvent::DownloadStarted { download_id: "one".into(), retry_of: None,
            buffer_id: bid, url: "https://fixture.test/file".into(), filename: "file".into(),
            total_bytes: None, save_path: "/tmp/file".into() }).await.unwrap();
        for cmd in ["list-downloads", "internal-bottom", "internal-activate", "internal-cancel-download"] {
            app.run_named_command(Some(wid), None, cmd, &[]).await.unwrap();
        }
        let (_, _, _, effects) = app
            .run_named_command(Some(wid), None, "internal-yank", &[])
            .await
            .unwrap();
        assert!(effects.iter().any(|e| matches!(
            e, AppEffect::ClipboardCopy { text, .. } if text == "/tmp/file"
        )));
        app.handle_engine_event(EngineEvent::DownloadProgress { download_id: "one".into(), received_bytes: 0,
            total_bytes: None, state: DownloadState::Cancelled }).await.unwrap();
        app.run_named_command(Some(wid), None, "internal-retry-download", &[]).await.unwrap();
        let actions: Vec<_> = mock.calls().into_iter().filter_map(|c| match c {
            MockCall::ControlDownload(a) => Some(a), _ => None,
        }).collect();
        assert_eq!(actions, [DownloadAction::Reveal { path: "/tmp/file".into() },
            DownloadAction::Cancel { id: "one".into() },
            DownloadAction::Retry { id: "one".into(), partition: "private_download".into(),
                url: "https://fixture.test/file".into(), source: Some(bid) }]);
        assert!(app.sqlite.list_downloads().unwrap().is_empty());
    }

    #[test]
    fn legacy_permission_rows_gain_first_party_embedder() {
        use crate::storage::SqliteStore;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sunami.db");
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch("CREATE TABLE permissions (profile_id TEXT, origin TEXT, permission TEXT,
            decision TEXT, updated_at INTEGER, PRIMARY KEY(profile_id, origin, permission));
            INSERT INTO permissions VALUES ('work','https://first.test','media','allow',1);").unwrap();
        drop(conn);
        let store = SqliteStore::open(&path).unwrap();
        let conn = rusqlite::Connection::open(&path).unwrap();
        let embedder: String = conn.query_row("SELECT embedder FROM permissions", [], |row| row.get(0)).unwrap();
        assert_eq!(embedder, "https://first.test");
        let work = StorageContext::Profile { name: "work".into() };
        let home = StorageContext::Profile { name: "home".into() };
        assert_eq!(store.get_permission(&work, &embedder, &embedder, "media").unwrap(), Some(true));
        assert_eq!(store.get_permission(&work, &embedder, "https://other.test", "media").unwrap(), None);
        assert_eq!(store.get_permission(&home, &embedder, &embedder, "media").unwrap(), None);
    }

    #[tokio::test]
    async fn private_storage_outlives_suspended_and_shared_runtimes() {
        use std::sync::Arc;
        use crate::app::BrowserApp;
        use crate::engine::{MockCall, MockEngineAdapter};
        use crate::storage::SqliteStore;

        let dir = tempfile::tempdir().unwrap();
        let mock = Arc::new(MockEngineAdapter::new());
        let mut app = BrowserApp::new(mock.clone(), dir.path().into(), dir.path().into(),
            SqliteStore::open_in_memory().unwrap()).unwrap();
        let ctx = StorageContext::Private { id: "parent".into() };
        let (win, _) = app.attach_window(80, 24, 8, 16, 1.0, vec![], ctx.clone(), None, true).await.unwrap();
        let parent = app.windows[&win].last_focused_web_buffer.unwrap();
        let (ids, _) = app.open_urls(vec!["about:blank".into()], ctx.clone(), false).await.unwrap();
        app.suspend_buffer(ids[0]).await.unwrap();
        app.focus_buffer_in_window(win, ids[0]).await.unwrap();
        app.delete_buffer(ids[0]).await.unwrap();
        app.suspend_buffer(parent).await.unwrap();
        assert!(!mock.calls().iter().any(|c| matches!(c, MockCall::ReleasePartition(_))));
        app.delete_buffer(parent).await.unwrap();
        let releases: Vec<_> = mock.calls().into_iter().filter_map(|c| match c {
            MockCall::ReleasePartition(partition) => Some(partition),
            _ => None,
        }).collect();
        assert_eq!(releases, [ctx.partition_name()]);
    }

    #[tokio::test]
    async fn restores_split_focus_and_consumes_matching_windows_in_order() {
        use std::sync::Arc;
        use crate::{app::BrowserApp, engine::MockEngineAdapter, storage::SqliteStore};
        let dir = tempfile::tempdir().unwrap();
        let new_app = || BrowserApp::new(Arc::new(MockEngineAdapter::new()),
            dir.path().into(), dir.path().into(), SqliteStore::open_in_memory().unwrap()).unwrap();
        let ctx = StorageContext::Profile { name: "work".into() };
        let mut app = new_app();
        let (one, _) = app.attach_window(80, 24, 8, 16, 1.0,
            vec!["https://a.test".into(), "https://b.test".into(), "https://hidden.test".into()],
            ctx.clone(), None, true).await.unwrap();
        let ids: Vec<_> = app.buffers.keys().copied().collect();
        app.windows.get_mut(&one).unwrap().pane_tree.split(SplitAxis::Horizontal, PaneId(90),
            PaneTarget::WebBuffer(ids[1]));
        let (two, _) = app.attach_window(80, 24, 8, 16, 1.0, vec!["https://c.test".into()],
            ctx.clone(), None, true).await.unwrap();
        let second_target = app.windows[&two].pane_tree.focused_leaf().target.clone();
        let private = StorageContext::Private { id: "excluded".into() };
        let (private_window, _) = app.attach_window(80, 24, 8, 16, 1.0,
            vec!["https://secret.test".into()], private, None, true).await.unwrap();
        let private_id = app.windows[&private_window].last_focused_web_buffer.unwrap();
        let tree = &mut app.windows.get_mut(&one).unwrap().pane_tree;
        tree.split(SplitAxis::Vertical, PaneId(91), PaneTarget::WebBuffer(private_id));
        tree.focused_pane = PaneId(90);
        app.save_session_now().unwrap();
        let path = dir.path().join("session.json");
        let saved = std::fs::read_to_string(&path).unwrap();
        assert!(!saved.contains("secret.test") && !saved.contains("excluded"));
        std::fs::write(&path, "damaged").unwrap(); // Restore this layout from the backup.
        drop(app);
        let mut app = new_app();
        let (one, snap) = app.attach_window(120, 30, 8, 16, 1.0, vec![], ctx.clone(), None, true).await.unwrap();
        assert_eq!(snap.panes.len(), 2);
        assert_eq!(app.windows[&one].pane_tree.focused_leaf().target, PaneTarget::WebBuffer(ids[1]));
        assert!(app.buffers[&ids[2]].active_runtime.is_none());
        let (two, _) = app.attach_window(80, 24, 8, 16, 1.0, vec![], ctx, None, true).await.unwrap();
        assert_eq!(app.windows[&two].pane_tree.focused_leaf().target, second_target);
        let mut old: serde_json::Value = serde_json::from_str(&saved).unwrap();
        old.as_object_mut().unwrap().remove("windows");
        old["active_buffer_id"] = serde_json::json!(ids[1]);
        std::fs::write(&path, old.to_string()).unwrap();
        let mut legacy = new_app();
        let (wid, _) = legacy.attach_window(80, 24, 8, 16, 1.0, vec![],
            StorageContext::Profile { name: "work".into() }, None, true).await.unwrap();
        assert_eq!(legacy.windows[&wid].last_focused_web_buffer, Some(ids[1]));

    }

    #[tokio::test]
    async fn closing_revisited_buffer_returns_to_most_recent_buffer() {
        use crate::app::BrowserApp;
        use crate::engine::MockEngineAdapter;
        use crate::storage::SqliteStore;
        use std::sync::Arc;

        let dir = tempfile::tempdir().unwrap();
        let mut app = BrowserApp::new(Arc::new(MockEngineAdapter::new()), dir.path().into(),
            dir.path().into(), SqliteStore::open_in_memory().unwrap()).unwrap();
        let context = StorageContext::Profile { name: "work".into() };
        let urls = ["https://a.test", "https://b.test", "https://c.test"].map(String::from);
        let (wid, _) = app.attach_window(80, 24, 8, 16, 1.0, urls.to_vec(), context, None, true)
            .await.unwrap();
        let [a, b, c] = urls.map(|url| app.buffers.values().find(|buf| buf.url == url).unwrap().id);
        for id in [b, c, b] {
            app.focus_buffer_in_window(wid, id).await.unwrap();
        }
        for expected in [c, a] {
            app.run_named_command(Some(wid), None, "delete-current-buffer", &[]).await.unwrap();
            let win = &app.windows[&wid];
            assert_eq!(win.pane_tree.focused_leaf().target, PaneTarget::WebBuffer(expected));
            assert_eq!(win.last_focused_web_buffer, Some(expected));
        }
    }

    #[tokio::test]
    async fn automatic_buffer_selection_respects_each_window_context() {
        use std::sync::Arc;
        use crate::app::BrowserApp;
        use crate::engine::{MockCall, MockEngineAdapter};
        use crate::storage::SqliteStore;

        let dir = tempfile::tempdir().unwrap();
        let mock = Arc::new(MockEngineAdapter::new());
        let mut app = BrowserApp::new(mock.clone(), dir.path().into(), dir.path().into(),
            SqliteStore::open_in_memory().unwrap()).unwrap();
        let mut windows = Vec::new();
        for context in [
            StorageContext::Profile { name: "personal".into() },
            StorageContext::Profile { name: "work".into() },
            StorageContext::Private { id: "private".into() },
            StorageContext::Ssh { host: "host".into(), session_id: "session".into() },
        ] {
            let (wid, _) = app.attach_window(80, 24, 8, 16, 1.0, vec![], context.clone(), None, true)
                .await.unwrap();
            let bid = app.windows[&wid].last_focused_web_buffer.unwrap();
            assert_eq!(app.buffers[&bid].context, context);
            assert!(mock.calls().iter().any(|call| matches!(call, MockCall::CreateRuntime {
                buffer_id, partition, ..
            } if *buffer_id == bid && *partition == context.partition_name())));
            windows.push((wid, bid));
        }
        let (personal_window, personal) = windows[0];
        let (work_window, work) = windows[1];
        app.focus_buffer_in_window(personal_window, work).await.unwrap();
        app.delete_buffer(work).await.unwrap();
        assert_eq!(app.windows[&personal_window].pane_tree.focused_leaf().target, PaneTarget::WebBuffer(personal));
        assert!(matches!(app.windows[&work_window].pane_tree.focused_leaf().target, PaneTarget::InternalBuffer(_)));
    }

    #[tokio::test]
    async fn permission_prompt_honors_keyboard_selection() {
        use std::sync::Arc;
        use crate::app::BrowserApp;
        use crate::engine::{MockCall, MockEngineAdapter};
        use crate::storage::SqliteStore;
        use sunami_proto::{EngineEvent, KeyCode, KeyEvent, KeyEventKind, Modifiers};

        let dir = tempfile::tempdir().unwrap();
        let mock = Arc::new(MockEngineAdapter::new());
        let mut app = BrowserApp::new(mock.clone(), dir.path().into(), dir.path().into(),
            SqliteStore::open_in_memory().unwrap()).unwrap();
        let context = StorageContext::Profile { name: "work".into() };
        let (wid, _) = app.attach_window(80, 24, 8, 16, 1.0, vec![], context.clone(), None, true)
            .await.unwrap();
        let (&bid, buf) = app.buffers.iter().next().unwrap();
        let generation = buf.active_runtime.unwrap();
        let key = |code| KeyEvent { code, modifiers: Modifiers::none(), kind: KeyEventKind::Press, text: None };
        for (index, (row, submit, allowed, saved)) in [
            (2, KeyCode::Enter, false, None),
            (0, KeyCode::Enter, true, None),
            (1, KeyCode::Enter, true, Some(true)),
            (0, KeyCode::Escape, false, None),
        ].into_iter().enumerate() {
            let origin = format!("https://site{index}.test");
            let request = |req_id| EngineEvent::PermissionRequested { req_id, buffer_id: bid,
                runtime_gen: generation, origin: origin.clone(), embedder: origin.clone(), permission: "location".into() };
            let id = index as u64 * 2;
            app.handle_engine_event(request(id)).await.unwrap();
            for _ in 0..row {
                app.handle_key_input(wid, key(KeyCode::Down)).await.unwrap();
            }
            app.handle_key_input(wid, key(submit)).await.unwrap();
            let answers = |id| mock.calls().into_iter().filter_map(|call| match call {
                MockCall::RespondPermission { req_id, allow } if req_id == id => Some(allow),
                _ => None,
            }).collect::<Vec<_>>();
            assert_eq!(answers(id), vec![allowed]);
            assert_eq!(app.sqlite.get_permission(&context, &origin, &origin, "location").unwrap(), saved);
            app.handle_engine_event(request(id + 1)).await.unwrap();
            assert_eq!(answers(id + 1), saved.into_iter().collect::<Vec<_>>());
            if saved.is_none() {
                assert!(app.windows[&wid].prompt.is_some());
                app.handle_key_input(wid, key(KeyCode::Escape)).await.unwrap();
            }
        }
    }

    #[tokio::test]
    async fn browser_app_session_privacy_recovery_and_idle_sleep() {
        use std::sync::Arc;
        use sunami_proto::{EngineEvent, HintItem, PixelRect, SleepReadiness};
        use tempfile::tempdir;

        use crate::app::BrowserApp;
        use crate::engine::{MockCall, MockEngineAdapter};
        use crate::session::SessionStore;
        use crate::storage::SqliteStore;

        let tmp = tempdir().unwrap();
        let cfg_dir = tmp.path().join("config");
        let data_dir = tmp.path().join("data");
        std::fs::create_dir_all(&cfg_dir).unwrap();
        std::fs::create_dir_all(&data_dir).unwrap();

        let mock = Arc::new(MockEngineAdapter::new());
        let sqlite = SqliteStore::open(&data_dir.join("sunami.db")).unwrap();
        let mut app = BrowserApp::new(mock.clone(), cfg_dir.clone(), data_dir.clone(), sqlite).unwrap();

        // Attach window with one normal profile URL.
        let (wid, snap) = app
            .attach_window(
                100,
                40,
                10,
                20,
                2.0,
                vec!["https://example.org".to_string()],
                StorageContext::Profile {
                    name: "default".to_string(),
                },
                None,
                true,
            )
            .await
            .unwrap();
        assert_eq!(snap.panes.len(), 1);
        let b1 = BufferId(1);
        let rg1 = app.buffers[&b1].active_runtime.unwrap();

        // Simulate navigation commit + title update.
        app.handle_engine_event(EngineEvent::NavigationCommitted {
            buffer_id: b1,
            runtime_gen: rg1,
            url: "https://example.org/docs".to_string(),
            is_in_page: false,
        })
        .await
        .unwrap();
        app.handle_engine_event(EngineEvent::TitleUpdated {
            buffer_id: b1,
            runtime_gen: rg1,
            title: "Example Docs".to_string(),
        })
        .await
        .unwrap();

        // Open an ephemeral private buffer and navigate inside it.
        let (_, _) = app
            .open_urls(
                vec!["https://secret.example".to_string()],
                StorageContext::Private {
                    id: "p1".to_string(),
                },
                false,
            )
            .await
            .unwrap();
        let b2 = BufferId(2);
        let rg2 = app.buffers[&b2].active_runtime.unwrap();
        app.handle_engine_event(EngineEvent::NavigationCommitted {
            buffer_id: b2,
            runtime_gen: rg2,
            url: "https://secret.example/token".to_string(),
            is_in_page: false,
        })
        .await
        .unwrap();

        // Verify SQLite never recorded private visit, while normal visit was saved.
        let visits = app.sqlite.recent_visits("default", 50).unwrap();
        assert!(visits.iter().any(|v| v.url == "https://example.org/docs"));
        assert!(!visits.iter().any(|v| v.url.contains("secret.example")));

        // Verify atomic session snapshot excludes private buffer.
        app.save_session_now().unwrap();
        let store = SessionStore::new(&data_dir);
        let (loaded_snap, warnings) = store.load();
        assert!(warnings.is_empty());
        let loaded = loaded_snap.unwrap();
        assert_eq!(loaded.buffers.len(), 1);
        assert_eq!(loaded.buffers[0].id, b1);

        // Hybrid hint test: populate mock hints and run follow-hint -> auto-follow.
        mock.set_hints(
            b2,
            vec![HintItem {
                hint_id: 77,
                code: "a".to_string(),
                text: "Download".to_string(),
                url: "https://secret.example/file".to_string(),
                tag: "a".to_string(),
                rect: PixelRect::default(),
            }],
        );
        let (_, _, _, effects) = app.run_named_command(Some(wid), None, "follow-hint", &[])
            .await
            .unwrap();
        let query = effects.into_iter().find_map(|effect| match effect {
            crate::app::AppEffect::QueryHints(q) => Some(q),
            _ => None,
        }).unwrap();
        use crate::engine::EngineAdapter;
        let hints = mock.query_hints(query.buffer, query.generation, &query.characters).await;
        app.finish_hint_query(query, hints).await.unwrap();
        assert!(app.windows[&wid].prompt.is_some());
        app.handle_text_input(wid, "a".to_string()).await.unwrap();
        assert!(app.windows[&wid].prompt.is_none());
        let calls = mock.calls();
        let click_idx = calls.iter().position(|c| {
            matches!(
                c,
                MockCall::ClickHint {
                    buffer_id,
                    hint_id: 77,
                    ..
                } if *buffer_id == b2
            )
        });
        let clear_idx = calls.iter().position(|c| {
            matches!(
                c,
                MockCall::ClearHints { buffer_id, .. } if *buffer_id == b2
            )
        });
        assert!(
            matches!((click_idx, clear_idx), (Some(c), Some(cl)) if c < cl),
            "ClickHint must execute before ClearHints: {calls:?}"
        );

        // Idle sleep protects dirty/audible tabs while sleeping clean background tabs.
        app.buffers.get_mut(&b1).unwrap().last_active_at = 1;
        mock.set_sleep_readiness(
            b1,
            SleepReadiness {
                safe_to_sleep: false,
                audible: true,
                media_capture: false,
                dirty_form: false,
            },
        );
        assert_eq!(app.run_idle_sleep_sweep(2000).await.unwrap(), 0);
        mock.set_sleep_readiness(
            b1,
            SleepReadiness {
                safe_to_sleep: true,
                audible: false,
                media_capture: false,
                dirty_form: false,
            },
        );
        assert_eq!(app.run_idle_sleep_sweep(2000).await.unwrap(), 1);
        assert_eq!(app.buffers[&b1].lifecycle, BufferLifecycle::Suspended);

        // Corrupt session set-aside + .bak recovery check.
        std::fs::write(store.session_path(), "{corrupt json").unwrap();
        let (recovered, rec_warnings) = store.load();
        assert!(recovered.is_some());
        assert!(!rec_warnings.is_empty());
        let corrupt_files: Vec<_> = std::fs::read_dir(&data_dir)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().starts_with("session.corrupt."))
            .collect();
        assert_eq!(corrupt_files.len(), 1);
    }

    #[test]
    fn resolve_effective_dpr_handles_override_retina_external_and_css_point_terminals() {
        use crate::app::resolve_effective_dpr;

        // Explicit client override wins (clamped to [0.5, 4.0]).
        assert_eq!(resolve_effective_dpr(1.5, 2.0, 16, 34), 1.5);
        assert_eq!(resolve_effective_dpr(8.0, 2.0, 16, 34), 4.0);
        assert_eq!(resolve_effective_dpr(0.2, 2.0, 16, 34), 0.5);

        // Auto (0.0) on Retina macOS display with physical-pixel cell dimensions (e.g. 16x34).
        assert_eq!(resolve_effective_dpr(0.0, 2.0, 16, 34), 2.0);

        // Auto on 1x external monitor (e.g. 8x17 cell, 1.0 display scale).
        assert_eq!(resolve_effective_dpr(0.0, 1.0, 8, 17), 1.0);

        // Auto on Retina display when terminal (e.g. iTerm2 / point-unit TTY) reports CSS-point cells (8x17).
        assert_eq!(resolve_effective_dpr(0.0, 2.0, 8, 17), 1.0);
    }

    #[test]
    fn shifted_punctuation_and_letters_resolve_under_kitty_modifiers() {
        use crate::keymap::{KeyStroke, KeymapManager, KeymapScheme, ResolveResult};
        use sunami_proto::{KeyCode, KeyEvent, KeyEventKind, Modifiers};

        let km = KeymapManager::new(KeymapScheme::Vi);
        let shifted = |ch| {
            KeyStroke::from_event(&KeyEvent {
                code: KeyCode::Char(ch),
                modifiers: Modifiers {
                    shift: true,
                    ..Modifiers::none()
                },
                kind: KeyEventKind::Press,
                text: None,
            })
        };

        assert_eq!(
            km.resolve(InputMode::Normal, false, &[shifted('?')]),
            ResolveResult::Exact("find-prev".to_string())
        );
        assert_eq!(
            km.resolve(InputMode::Normal, false, &[shifted(':')]),
            ResolveResult::Exact("execute-command".to_string())
        );
        assert_eq!(
            km.resolve(InputMode::Normal, false, &[shifted('+')]),
            ResolveResult::Exact("zoom-in".to_string())
        );
        assert_eq!(
            km.resolve(InputMode::Normal, false, &[shifted('G')]),
            ResolveResult::Exact("scroll-to-bottom".to_string())
        );

        let c_s_esc = KeyStroke::from_event(&KeyEvent {
            code: KeyCode::Escape,
            modifiers: Modifiers {
                ctrl: true,
                shift: true,
                ..Modifiers::none()
            },
            kind: KeyEventKind::Press,
            text: None,
        });
        assert_eq!(
            km.resolve(InputMode::Passthrough, false, &[c_s_esc]),
            ResolveResult::Exact("vi-normal-mode".to_string())
        );
    }

    #[test]
    fn prompt_raw_url_priority_leading_space_hints_file_raw_and_shift_tab() {
        use crate::prompt::{
            PromptActionKind, PromptCandidate, PromptKind, PromptOutcome, PromptSession,
        };
        use sunami_proto::{KeyCode, KeyEvent, KeyEventKind, Modifiers, RuntimeGen};

        let key = |code| KeyEvent {
            code,
            modifiers: Modifiers::none(),
            kind: KeyEventKind::Press,
            text: None,
        };

        // 1. SetUrl prioritizes edited raw URL over matching open buffer unless Down is pressed.
        let cands = vec![PromptCandidate {
            id: "buf_1".into(),
            primary: "Sub".into(),
            secondary: "http://127.0.0.1/page/sub".into(),
            source_label: "Open Buffer".into(),
            hint_code: None,
            payload: serde_json::json!({ "url": "http://127.0.0.1/page/sub" }),
        }];
        let mut set_url = PromptSession::new(
            PromptKind::SetUrl,
            "Open URL",
            "http://127.0.0.1/page/sub",
            cands.clone(),
            PromptActionKind::NavigateCurrent,
            vec![],
        );
        for _ in 0..4 {
            set_url.handle_key(&key(KeyCode::Backspace));
        }
        assert_eq!(set_url.input, "http://127.0.0.1/page");
        match set_url.handle_key(&key(KeyCode::Enter)) {
            PromptOutcome::Execute { action, targets, .. } => {
                assert_eq!(action, PromptActionKind::NavigateCurrent);
                assert_eq!(
                    targets[0].payload.get("url").and_then(|v| v.as_str()),
                    Some("http://127.0.0.1/page")
                );
            }
            other => panic!("expected raw URL Execute, got {other:?}"),
        }

        // Pressing Down picks the candidate suggestion below RawInput.
        let mut set_url_pick = PromptSession::new(
            PromptKind::SetUrl,
            "Open URL",
            "page",
            cands,
            PromptActionKind::NavigateCurrent,
            vec![],
        );
        set_url_pick.handle_key(&key(KeyCode::Down));
        match set_url_pick.handle_key(&key(KeyCode::Enter)) {
            PromptOutcome::Execute { targets, .. } => {
                assert_eq!(targets[0].id, "buf_1");
            }
            other => panic!("expected candidate Execute, got {other:?}"),
        }

        // 2. FollowHint leading space disables auto-follow and lets fuzzy search match.
        let mut hints = PromptSession::new(
            PromptKind::FollowHint { buffer_id: BufferId(1) },
            "Follow Hint",
            "",
            vec![PromptCandidate {
                id: "h1".into(),
                primary: "Alpha Link".into(),
                secondary: "http://example.com".into(),
                source_label: "Hint".into(),
                hint_code: Some("a".into()),
                payload: serde_json::json!({ "hint_id": 1 }),
            }],
            PromptActionKind::ClickHint { new_tab: false },
            vec![],
        );
        assert!(matches!(hints.insert_text(" a"), PromptOutcome::LiveInputChanged(_)));
        assert!(matches!(hints.handle_key(&key(KeyCode::Enter)), PromptOutcome::Execute { .. }));

        // 3. FileChooser allows raw path submission when candidate list is empty.
        let mut chooser = PromptSession::new(
            PromptKind::FileChooser {
                runtime_gen: RuntimeGen(1),
                req_id: 1,
                buffer_id: BufferId(1),
                multiple: false,
            },
            "Choose File",
            "",
            vec![],
            PromptActionKind::SubmitFiles,
            vec![],
        );
        chooser.insert_text("/tmp/upload.txt");
        match chooser.handle_key(&key(KeyCode::Enter)) {
            PromptOutcome::Execute { action, input, .. } => {
                assert_eq!(action, PromptActionKind::SubmitFiles);
                assert_eq!(input, "/tmp/upload.txt");
            }
            other => panic!("expected FileChooser raw submit, got {other:?}"),
        }

        // 4. BackTab / Shift+Tab moves back and unmarks.
        let mut multi = PromptSession::new(
            PromptKind::SwitchBuffer,
            "Switch Buffer",
            "",
            vec![
                PromptCandidate {
                    id: "b1".into(),
                    primary: "One".into(),
                    secondary: String::new(),
                    source_label: "Buffer".into(),
                    hint_code: None,
                    payload: serde_json::json!({}),
                },
                PromptCandidate {
                    id: "b2".into(),
                    primary: "Two".into(),
                    secondary: String::new(),
                    source_label: "Buffer".into(),
                    hint_code: None,
                    payload: serde_json::json!({}),
                },
            ],
            PromptActionKind::SwitchBuffer,
            vec![],
        );
        multi.handle_key(&key(KeyCode::Tab));
        assert!(multi.marked_ids.contains("b1"));
        multi.handle_key(&key(KeyCode::BackTab));
        assert!(!multi.marked_ids.contains("b1"));
    }

    #[tokio::test]
    async fn app_close_pane_reader_mode_manual_modes_and_background_hint() {
        use std::sync::Arc;
        use sunami_proto::EngineEvent;

        use crate::{
            app::BrowserApp,
            engine::{MockCall, MockEngineAdapter},
            storage::SqliteStore,
        };

        let dir = tempfile::tempdir().unwrap();
        let mock = Arc::new(MockEngineAdapter::new());
        let mut app = BrowserApp::new(
            mock.clone(),
            dir.path().into(),
            dir.path().into(),
            SqliteStore::open_in_memory().unwrap(),
        )
        .unwrap();

        let (wid, _) = app
            .attach_window(
                80,
                25,
                10,
                20,
                1.0,
                vec!["https://example.test/start".into()],
                StorageContext::Profile {
                    name: "default".into(),
                },
                None,
                true,
            )
            .await
            .unwrap();
        let bid = app.windows[&wid].last_focused_web_buffer.unwrap();
        let first_pane = app.windows[&wid].pane_tree.focused_pane;
        let rg = app.buffers[&bid].active_runtime.unwrap();

        // Split and close restores viewport ownership to the surviving pane.
        app.run_named_command(Some(wid), None, "split-vertical", &[])
            .await
            .unwrap();
        assert_ne!(app.windows[&wid].pane_tree.focused_pane, first_pane);
        app.run_named_command(Some(wid), None, "close-pane", &[])
            .await
            .unwrap();
        assert_eq!(
            app.viewport_owners.owner(bid),
            Some((wid, app.windows[&wid].pane_tree.focused_pane))
        );

        // Manual dark-mode and no-script-mode survive reload NavigationCommitted, and dark CSS re-inserts.
        let (ok, msg, _, _) = app
            .run_named_command(Some(wid), None, "toggle-dark-mode", &[])
            .await
            .unwrap();
        assert!(ok && msg == "dark-mode enabled");
        let (ok, next_msg, _, _) = app
            .run_named_command(Some(wid), None, "scroll-down", &[])
            .await
            .unwrap();
        assert!(ok);
        assert_eq!(next_msg, "executed scroll-down");
        assert!(app.windows[&wid].echo_message.is_none());
        app.run_named_command(Some(wid), None, "toggle-no-script-mode", &[])
            .await
            .unwrap();
        mock.clear_calls();
        app.handle_engine_event(EngineEvent::NavigationCommitted {
            buffer_id: bid,
            runtime_gen: rg,
            url: "https://example.test/start".into(),
            is_in_page: false,
        })
        .await
        .unwrap();
        assert!(app.buffers[&bid].has_mode("dark-mode"));
        assert!(app.buffers[&bid].has_mode("no-script-mode"));
        assert!(
            mock.calls()
                .iter()
                .any(|c| matches!(c, MockCall::InsertCss { buffer_id, .. } if *buffer_id == bid))
        );

        // Reader mode keeps history/URL clean on data:text/html and restores origin URL on toggle off.
        mock.clear_calls();
        app.run_named_command(Some(wid), None, "toggle-reader-mode", &[])
            .await
            .unwrap();
        assert!(app.buffers[&bid].has_mode("reader-mode"));
        app.handle_engine_event(EngineEvent::NavigationCommitted {
            buffer_id: bid,
            runtime_gen: rg,
            url: "data:text/html;charset=utf-8,reader".into(),
            is_in_page: false,
        })
        .await
        .unwrap();
        assert_eq!(app.buffers[&bid].url, "https://example.test/start");
        app.run_named_command(Some(wid), None, "toggle-reader-mode", &[])
            .await
            .unwrap();
        assert!(mock.calls().iter().any(|c| matches!(
            c,
            MockCall::Navigate { url, .. } if url == "https://example.test/start"
        )));

        // Background hint open (popup_id: None, disposition: "background-tab") does not steal focus.
        app.handle_engine_event(EngineEvent::OpenPopupRequested {
            popup_id: None,
            parent_buffer_id: bid,
            runtime_gen: rg,
            url: "https://example.test/bg".into(),
            disposition: "background-tab".into(),
            partition: "persist:profile_default".into(),
        })
        .await
        .unwrap();
        assert_eq!(app.buffers.len(), 2);
        assert_eq!(app.windows[&wid].last_focused_web_buffer, Some(bid));
    }

    #[test]
    fn file_chooser_raw_path_priority_and_downloads_basename_display() {
        use crate::command::CommandRegistry;
        use crate::internal_buffers::{InternalTarget, build_internal_buffer_view};
        use crate::keymap::{KeymapManager, KeymapScheme};
        use crate::prompt::{PromptActionKind, PromptCandidate, PromptKind, PromptOutcome, PromptSession};
        use crate::storage::DownloadRecord;
        use sunami_proto::{DownloadState, InternalBufferKind, KeyCode, KeyEvent, KeyEventKind, Modifiers};

        let mut chooser = PromptSession::new(
            PromptKind::FileChooser {
                runtime_gen: RuntimeGen(1),
                req_id: 9,
                buffer_id: BufferId(1),
                multiple: false,
            },
            "Choose File",
            "",
            vec![PromptCandidate {
                id: "/home/user/tmp/other.txt".into(),
                primary: "other.txt".into(),
                secondary: "/home/user/tmp/other.txt".into(),
                source_label: "File".into(),
                hint_code: None,
                payload: serde_json::json!({ "path": "/home/user/tmp/other.txt" }),
            }],
            PromptActionKind::SubmitFiles,
            vec![],
        );
        let typed_path = "/tmp/hello-upload.txt";
        chooser.insert_text(typed_path);
        let outcome = chooser.handle_key(&KeyEvent {
            code: KeyCode::Enter,
            modifiers: Modifiers::none(),
            kind: KeyEventKind::Press,
            text: None,
        });
        match outcome {
            PromptOutcome::Execute { action, targets, .. } => {
                assert_eq!(action, PromptActionKind::SubmitFiles);
                assert_eq!(
                    targets[0].payload.get("path").and_then(|v| v.as_str()),
                    Some(typed_path)
                );
            }
            other => panic!("unexpected FileChooser outcome: {other:?}"),
        }

        let dl = DownloadRecord {
            id: "dl_1".into(),
            context: StorageContext::Profile { name: "default".into() },
            source: Some(BufferId(1)),
            url: "http://127.0.0.1/download-slow".into(),
            save_path: "/very/long/isolated/temp/dir/Downloads/test-dl.txt".into(),
            total_bytes: Some(12),
            received_bytes: 12,
            state: DownloadState::Completed,
            started_at: 1,
        };
        let cmds = CommandRegistry::new();
        let km = KeymapManager::new(KeymapScheme::Vi);
        let view = build_internal_buffer_view(
            InternalBufferKind::Downloads,
            &[],
            None,
            &cmds,
            &km,
            &[dl],
            &[],
        );
        assert!(view[2].text.contains("test-dl.txt"));
        assert!(!view[2].text.contains("/very/long/isolated/temp/dir/Downloads/"));
        assert!(matches!(&view[2].target, InternalTarget::Download(id) if id == "dl_1"));
    }

    #[test]
    fn vi_yank_bindings_and_internal_precedence() {
        use crate::keymap::{KeyStroke, KeymapManager, KeymapScheme, ResolveResult};
        use sunami_proto::{KeyCode, KeyEvent, KeyEventKind, Modifiers};

        let km = KeymapManager::new(KeymapScheme::Vi);
        let key = |ch| {
            KeyStroke::from_event(&KeyEvent {
                code: KeyCode::Char(ch),
                modifiers: Modifiers::none(),
                kind: KeyEventKind::Press,
                text: None,
            })
        };

        assert_eq!(
            km.resolve(InputMode::Normal, false, &[key('y')]),
            ResolveResult::Prefix
        );
        assert_eq!(
            km.resolve(InputMode::Normal, false, &[key('y'), key('y')]),
            ResolveResult::Exact("copy-selection".to_string())
        );
        assert_eq!(
            km.resolve(InputMode::Normal, false, &[key('y'), key('u')]),
            ResolveResult::Exact("copy-url".to_string())
        );
        assert_eq!(
            km.resolve(InputMode::Normal, false, &[key('y'), key('t')]),
            ResolveResult::Exact("copy-title".to_string())
        );
        assert_eq!(
            km.resolve(InputMode::Normal, false, &[key('y'), key('f')]),
            ResolveResult::Exact("copy-hint-url".to_string())
        );
        assert_eq!(
            km.resolve(InputMode::Normal, false, &[key('u')]),
            ResolveResult::Exact("reopen-last-buffer".to_string())
        );
        assert_eq!(
            km.resolve(InputMode::Normal, true, &[key('y')]),
            ResolveResult::Exact("internal-yank".to_string())
        );
    }

    #[tokio::test]
    async fn list_buffers_projects_headless_and_live_buffers_in_id_order() {
        use std::sync::Arc;
        use crate::app::BrowserApp;
        use crate::engine::MockEngineAdapter;
        use crate::storage::SqliteStore;

        let dir = tempfile::tempdir().unwrap();
        let mock = Arc::new(MockEngineAdapter::new());
        let mut app = BrowserApp::new(
            mock,
            dir.path().into(),
            dir.path().into(),
            SqliteStore::open_in_memory().unwrap(),
        )
        .unwrap();

        assert!(app.list_buffers().is_empty());

        let default_ctx = StorageContext::Profile {
            name: "default".into(),
        };
        let work_ctx = StorageContext::Profile {
            name: "work".into(),
        };
        let private_ctx = StorageContext::Private {
            id: "priv-1".into(),
        };

        let (default_ids, _) = app
            .open_urls(
                vec!["https://a.test/".into(), "https://b.test/".into()],
                default_ctx.clone(),
                true,
            )
            .await
            .unwrap();
        let (work_ids, _) = app
            .open_urls(vec!["https://work.test/".into()], work_ctx.clone(), true)
            .await
            .unwrap();
        let (private_ids, _) = app
            .open_urls(vec!["https://secret.test/".into()], private_ctx.clone(), true)
            .await
            .unwrap();

        let listed = app.list_buffers();
        assert_eq!(listed.len(), 4);
        assert_eq!(
            listed.iter().map(|b| b.id).collect::<Vec<_>>(),
            vec![default_ids[0], default_ids[1], work_ids[0], private_ids[0]]
        );
        assert_eq!(listed[0].url, "https://a.test/");
        assert_eq!(listed[0].title, "https://a.test/");
        assert_eq!(listed[0].context, default_ctx);
        assert_eq!(listed[0].lifecycle, BufferLifecycle::Unloaded);
        assert_eq!(listed[0].modes, app.config.default_modes_for_profile("default"));
        assert!(!listed[0].is_pinned);
        assert!(!listed[0].is_devtools);
        assert_eq!(listed[2].context, work_ctx);
        assert_eq!(listed[3].context, private_ctx);

        // Pin one buffer and attach a window to wake the first default buffer.
        app.buffers.get_mut(&work_ids[0]).unwrap().is_pinned = true;
        app.attach_window(80, 24, 10, 20, 1.0, vec![], default_ctx, None, true)
            .await
            .unwrap();

        let updated = app.list_buffers();
        assert_eq!(updated[0].lifecycle, BufferLifecycle::Loading);
        assert_eq!(updated[1].lifecycle, BufferLifecycle::Unloaded);
        assert!(updated[2].is_pinned);
    }
}
