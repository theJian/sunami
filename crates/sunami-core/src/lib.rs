pub mod buffer;
pub mod engine;
pub mod history;
pub mod pane;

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

        assert!(!buf.mark_live(gen1));
        assert_eq!(buf.lifecycle, BufferLifecycle::Loading);
        assert!(buf.mark_live(gen2));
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
}
