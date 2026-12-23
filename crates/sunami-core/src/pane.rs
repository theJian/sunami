use std::collections::{BTreeMap, HashMap};

use sunami_proto::{
    BorderCell, BufferId, CellRect, Direction, InternalBufferKind, MouseEvent, PaneId, PixelRect,
    SplitAxis, ViewportSpec, WindowId,
};

/// Undo the terminal's page placement, then convert to Chromium CSS pixels.
/// A prompt clips both rectangles by the same fraction, so use their full sizes.
pub fn map_mouse_to_viewport(mouse: MouseEvent, pane: PixelRect, viewport: ViewportSpec) -> MouseEvent {
    let map = |offset: u32, displayed: u32, source: u32| {
        let css_size = (f64::from(source) / viewport.dpr).floor().max(1.0);
        (f64::from(offset) * css_size / f64::from(displayed.max(1))).min(css_size - 1.0) as u32
    };
    MouseEvent {
        x_px: map(mouse.x_px.saturating_sub(pane.x), pane.width, viewport.width_px),
        y_px: map(mouse.y_px.saturating_sub(pane.y), pane.height, viewport.height_px),
        ..mouse
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PaneTarget {
    WebBuffer(BufferId),
    InternalBuffer(InternalBufferKind),
}

#[derive(Debug, Clone, PartialEq)]
pub struct PaneState {
    pub id: PaneId,
    pub target: PaneTarget,
    pub cell_rect: CellRect,
    pub pixel_rect: PixelRect,
    pub visible_rows: u16,
    pub crop_height_px: u32,
    pub(crate) inspector_fraction: Option<f32>,
    pub internal_scroll: usize,
    pub internal_selected: usize,
}

impl PaneState {
    pub fn new(id: PaneId, target: PaneTarget) -> Self {
        Self {
            id,
            target,
            cell_rect: CellRect::default(),
            pixel_rect: PixelRect::default(),
            visible_rows: 0,
            crop_height_px: 0,
            inspector_fraction: None,
            internal_scroll: 0,
            internal_selected: 0,
        }
    }
}

/// Binary split pane tree owned by an attached Window.
#[derive(Debug, Clone)]
pub enum PaneNode {
    Split {
        axis: SplitAxis,
        ratio: f32,
        first: Box<PaneNode>,
        second: Box<PaneNode>,
    },
    Leaf(PaneState),
}

impl PaneNode {
    fn divider_cells(&self) -> u16 {
        match self {
            Self::Leaf(leaf) if leaf.inspector_fraction.is_some() => 0,
            _ => 1,
        }
    }

    fn split_sizes(&self, usable: u16, first_ratio: f32) -> (u16, u16) {
        let cells = |share: f32| (usable as f32 * share).round().clamp(1.0, (usable - 1) as f32) as u16;
        if let Self::Leaf(leaf) = self && let Some(share) = leaf.inspector_fraction {
            let inspector = cells(share);
            return (usable - inspector, inspector);
        }
        let first = cells(first_ratio.clamp(0.1, 0.9));
        (first, usable - first)
    }

    pub fn split_leaf(
        &mut self,
        target_id: PaneId,
        axis: SplitAxis,
        new_id: PaneId,
        new_target: PaneTarget,
    ) -> bool {
        match self {
            PaneNode::Leaf(leaf) if leaf.id == target_id => {
                let first = Box::new(PaneNode::Leaf(leaf.clone()));
                let second = Box::new(PaneNode::Leaf(PaneState::new(new_id, new_target)));
                *self = PaneNode::Split {
                    axis,
                    ratio: 0.5,
                    first,
                    second,
                };
                true
            }
            PaneNode::Leaf(_) => false,
            PaneNode::Split { first, second, .. } => {
                first.split_leaf(target_id, axis, new_id, new_target.clone())
                    || second.split_leaf(target_id, axis, new_id, new_target)
            }
        }
    }

    pub fn close_leaf(&mut self, target_id: PaneId) -> CloseOutcome {
        match self {
            PaneNode::Leaf(leaf) => {
                if leaf.id == target_id {
                    CloseOutcome::MatchedRoot
                } else {
                    CloseOutcome::NotFound
                }
            }
            PaneNode::Split { first, second, .. } => {
                if let PaneNode::Leaf(l) = first.as_ref()
                    && l.id == target_id
                {
                    let replacement = second.clone();
                    let next_focus = replacement.first_leaf_id();
                    *self = *replacement;
                    return CloseOutcome::Closed { next_focus };
                }
                if let PaneNode::Leaf(r) = second.as_ref()
                    && r.id == target_id
                {
                    let replacement = first.clone();
                    let next_focus = replacement.first_leaf_id();
                    *self = *replacement;
                    return CloseOutcome::Closed { next_focus };
                }
                match first.close_leaf(target_id) {
                    CloseOutcome::Closed { next_focus } => CloseOutcome::Closed { next_focus },
                    _ => second.close_leaf(target_id),
                }
            }
        }
    }

    pub fn first_leaf_id(&self) -> PaneId {
        match self {
            PaneNode::Leaf(l) => l.id,
            PaneNode::Split { first, .. } => first.first_leaf_id(),
        }
    }

    pub fn leaf_count(&self) -> usize {
        match self {
            PaneNode::Leaf(_) => 1,
            PaneNode::Split { first, second, .. } => first.leaf_count() + second.leaf_count(),
        }
    }

    pub fn balance(&mut self) {
        if let PaneNode::Split {
            ratio,
            first,
            second,
            ..
        } = self
        {
            let a = first.leaf_count() as f32;
            let b = second.leaf_count() as f32;
            *ratio = (a / (a + b)).clamp(0.1, 0.9);
            first.balance();
            second.balance();
        }
    }

    pub fn find_leaf(&self, id: PaneId) -> Option<&PaneState> {
        self.find_leaf_by(|leaf| leaf.id == id)
    }

    fn find_leaf_by(&self, matches: impl Fn(&PaneState) -> bool + Copy) -> Option<&PaneState> {
        match self {
            PaneNode::Leaf(leaf) => matches(leaf).then_some(leaf),
            PaneNode::Split { first, second, .. } => {
                first.find_leaf_by(matches).or_else(|| second.find_leaf_by(matches))
            }
        }
    }

    pub(crate) fn set_pair_axis(&mut self, page: PaneId, host: PaneId, next: SplitAxis) -> bool {
        let Self::Split { first, second, axis, .. } = self else { return false };
        if matches!((&**first, &**second), (Self::Leaf(a), Self::Leaf(b)) if a.id == page && b.id == host) {
            *axis = next;
            return true;
        }
        first.set_pair_axis(page, host, next) || second.set_pair_axis(page, host, next)
    }

    pub fn find_leaf_mut(&mut self, id: PaneId) -> Option<&mut PaneState> {
        match self {
            PaneNode::Leaf(l) if l.id == id => Some(l),
            PaneNode::Leaf(_) => None,
            PaneNode::Split { first, second, .. } => {
                first.find_leaf_mut(id).or_else(|| second.find_leaf_mut(id))
            }
        }
    }

    pub fn leaves(&self) -> Vec<&PaneState> {
        let mut out = Vec::new();
        self.collect_leaves(&mut out);
        out
    }

    fn collect_leaves<'a>(&'a self, out: &mut Vec<&'a PaneState>) {
        match self {
            PaneNode::Leaf(l) => out.push(l),
            PaneNode::Split { first, second, .. } => {
                first.collect_leaves(out);
                second.collect_leaves(out);
            }
        }
    }

    pub fn layout(
        &mut self,
        area: CellRect,
        cell_w: u16,
        cell_h: u16,
        focused_pane: PaneId,
        prompt_top_row: u16,
        borders: &mut BTreeMap<(u16, u16), (char, bool)>,
    ) -> bool {
        match self {
            PaneNode::Leaf(leaf) => {
                leaf.cell_rect = area;
                leaf.pixel_rect = PixelRect {
                    x: u32::from(area.col) * u32::from(cell_w),
                    y: u32::from(area.row) * u32::from(cell_h),
                    width: u32::from(area.cols) * u32::from(cell_w),
                    height: u32::from(area.rows) * u32::from(cell_h),
                };
                // Non-reflowing bottom Prompt Buffer crop: clip visible rows without resizing WebContents.
                let pane_end_row = area.row.saturating_add(area.rows);
                let visible_end = pane_end_row.min(prompt_top_row);
                leaf.visible_rows = visible_end.saturating_sub(area.row);
                leaf.crop_height_px = u32::from(leaf.visible_rows) * u32::from(cell_h);
                leaf.id == focused_pane
            }
            PaneNode::Split {
                axis,
                ratio,
                first,
                second,
            } => match axis {
                SplitAxis::Horizontal => {
                    let gap = second.divider_cells();
                    if area.cols < 2 + gap {
                        let first_focused = first.layout(
                            area,
                            cell_w,
                            cell_h,
                            focused_pane,
                            prompt_top_row,
                            borders,
                        );
                        let _ = second.layout(
                            CellRect::default(),
                            cell_w,
                            cell_h,
                            focused_pane,
                            prompt_top_row,
                            borders,
                        );
                        return first_focused;
                    }
                    let usable = area.cols - gap;
                    let (first_cols, second_cols) = second.split_sizes(usable, *ratio);
                    let divider_col = area.col + first_cols;

                    let left_rect = CellRect {
                        col: area.col,
                        row: area.row,
                        cols: first_cols,
                        rows: area.rows,
                    };
                    let right_rect = CellRect {
                        col: divider_col + gap,
                        row: area.row,
                        cols: second_cols,
                        rows: area.rows,
                    };

                    let f1 = first.layout(
                        left_rect,
                        cell_w,
                        cell_h,
                        focused_pane,
                        prompt_top_row,
                        borders,
                    );
                    let f2 = second.layout(
                        right_rect,
                        cell_w,
                        cell_h,
                        focused_pane,
                        prompt_top_row,
                        borders,
                    );
                    let active = f1 || f2;
                    if gap == 0 {
                        return active;
                    }
                    for r in area.row..area.row + area.rows {
                        if r >= prompt_top_row {
                            continue;
                        }
                        insert_border_glyph(borders, divider_col, r, '│', active);
                    }
                    active
                }
                SplitAxis::Vertical => {
                    let gap = second.divider_cells();
                    if area.rows < 2 + gap {
                        let first_focused = first.layout(
                            area,
                            cell_w,
                            cell_h,
                            focused_pane,
                            prompt_top_row,
                            borders,
                        );
                        let _ = second.layout(
                            CellRect::default(),
                            cell_w,
                            cell_h,
                            focused_pane,
                            prompt_top_row,
                            borders,
                        );
                        return first_focused;
                    }
                    let usable = area.rows - gap;
                    let (first_rows, second_rows) = second.split_sizes(usable, *ratio);
                    let divider_row = area.row + first_rows;

                    let top_rect = CellRect {
                        col: area.col,
                        row: area.row,
                        cols: area.cols,
                        rows: first_rows,
                    };
                    let bot_rect = CellRect {
                        col: area.col,
                        row: divider_row + gap,
                        cols: area.cols,
                        rows: second_rows,
                    };

                    let f1 = first.layout(
                        top_rect,
                        cell_w,
                        cell_h,
                        focused_pane,
                        prompt_top_row,
                        borders,
                    );
                    let f2 = second.layout(
                        bot_rect,
                        cell_w,
                        cell_h,
                        focused_pane,
                        prompt_top_row,
                        borders,
                    );
                    let active = f1 || f2;
                    if gap > 0 && divider_row < prompt_top_row {
                        for c in area.col..area.col + area.cols {
                            insert_border_glyph(borders, c, divider_row, '─', active);
                        }
                    }
                    active
                }
            },
        }
    }
}

fn insert_border_glyph(
    borders: &mut BTreeMap<(u16, u16), (char, bool)>,
    col: u16,
    row: u16,
    ch: char,
    focused: bool,
) {
    borders
        .entry((col, row))
        .and_modify(|(existing, ex_focused)| {
            *ex_focused |= focused;
            if *existing != ch {
                *existing = '┼';
            }
        })
        .or_insert((ch, focused));
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseOutcome {
    Closed { next_focus: PaneId },
    MatchedRoot,
    NotFound,
}

/// Manages a Window's split pane tree, layout, and directional focus navigation.
#[derive(Debug, Clone)]
pub struct PaneTree {
    pub root: PaneNode,
    pub focused_pane: PaneId,
}

impl PaneTree {
    pub fn new(initial_pane_id: PaneId, target: PaneTarget) -> Self {
        Self {
            root: PaneNode::Leaf(PaneState::new(initial_pane_id, target)),
            focused_pane: initial_pane_id,
        }
    }

    pub fn split(
        &mut self,
        axis: SplitAxis,
        new_pane_id: PaneId,
        new_target: PaneTarget,
    ) -> bool {
        if self
            .root
            .split_leaf(self.focused_pane, axis, new_pane_id, new_target)
        {
            self.focused_pane = new_pane_id;
            true
        } else {
            false
        }
    }

    pub fn close_focused(&mut self) -> bool {
        match self.root.close_leaf(self.focused_pane) {
            CloseOutcome::Closed { next_focus } => {
                self.focused_pane = next_focus;
                true
            }
            CloseOutcome::MatchedRoot | CloseOutcome::NotFound => false,
        }
    }

    pub fn close_other_panes(&mut self) -> bool {
        if let Some(leaf) = self.root.find_leaf(self.focused_pane).cloned() {
            if self.root.leaf_count() <= 1 {
                return false;
            }
            self.root = PaneNode::Leaf(leaf);
            true
        } else {
            false
        }
    }

    pub fn balance(&mut self) {
        self.root.balance();
    }

    pub fn focused_leaf(&self) -> &PaneState {
        self.root
            .find_leaf(self.focused_pane)
            .expect("focused_pane must exist in PaneTree")
    }

    pub fn focused_leaf_mut(&mut self) -> &mut PaneState {
        self.root
            .find_leaf_mut(self.focused_pane)
            .expect("focused_pane must exist in PaneTree")
    }

    pub fn compute_layout(
        &mut self,
        term_cols: u16,
        term_rows: u16,
        cell_w: u16,
        cell_h: u16,
        prompt_rows: u16,
    ) -> Vec<BorderCell> {
        let pane_rows = term_rows.saturating_sub(1); // Reserve bottom row for global status/echo bar.
        let prompt_top_row = pane_rows.saturating_sub(prompt_rows);
        let full_area = CellRect {
            col: 0,
            row: 0,
            cols: term_cols,
            rows: pane_rows,
        };
        let mut borders = BTreeMap::new();
        self.root.layout(
            full_area,
            cell_w,
            cell_h,
            self.focused_pane,
            prompt_top_row,
            &mut borders,
        );
        borders
            .into_iter()
            .map(|((col, row), (ch, focused))| BorderCell {
                col,
                row,
                ch,
                focused,
            })
            .collect()
    }

    pub fn focus_next(&mut self) -> Option<PaneId> {
        let leaves = self.root.leaves();
        if leaves.len() <= 1 {
            return None;
        }
        let pos = leaves
            .iter()
            .position(|l| l.id == self.focused_pane)
            .unwrap_or(0);
        let next_id = leaves[(pos + 1) % leaves.len()].id;
        self.focused_pane = next_id;
        Some(next_id)
    }

    pub fn focus_direction(&mut self, dir: Direction) -> Option<PaneId> {
        let cur = self.focused_leaf().cell_rect;
        let cur_cx = f32::from(cur.col) + f32::from(cur.cols) * 0.5;
        let cur_cy = f32::from(cur.row) + f32::from(cur.rows) * 0.5;

        let mut best: Option<(PaneId, f32)> = None;
        for leaf in self.root.leaves() {
            if leaf.id == self.focused_pane {
                continue;
            }
            let r = leaf.cell_rect;
            let cx = f32::from(r.col) + f32::from(r.cols) * 0.5;
            let cy = f32::from(r.row) + f32::from(r.rows) * 0.5;

            let valid = match dir {
                Direction::Left => r.col + r.cols <= cur.col,
                Direction::Right => r.col >= cur.col + cur.cols,
                Direction::Up => r.row + r.rows <= cur.row,
                Direction::Down => r.row >= cur.row + cur.rows,
            };
            if !valid {
                continue;
            }

            let dist = match dir {
                Direction::Left | Direction::Right => {
                    (cx - cur_cx).abs() + (cy - cur_cy).abs() * 2.0
                }
                Direction::Up | Direction::Down => {
                    (cy - cur_cy).abs() + (cx - cur_cx).abs() * 2.0
                }
            };
            if best.is_none_or(|(_, best_dist)| dist < best_dist) {
                best = Some((leaf.id, dist));
            }
        }
        if let Some((next_id, _)) = best {
            self.focused_pane = next_id;
            Some(next_id)
        } else {
            None
        }
    }

    pub fn pane_at_pixel(&self, x_px: u32, y_px: u32) -> Option<&PaneState> {
        self.root.find_leaf_by(|leaf| {
            let p = leaf.pixel_rect;
            x_px >= p.x
                && x_px < p.x + p.width
                && y_px >= p.y
                && y_px < p.y + leaf.crop_height_px
        })
    }
}

/// Ensures each live `WebBuffer` has exactly one viewport-owning pane driving Chromium size.
#[derive(Debug, Clone, Default)]
pub struct ViewportOwnershipMap {
    owners: HashMap<BufferId, (WindowId, PaneId)>,
    focus_order: Vec<(WindowId, PaneId)>,
}

impl ViewportOwnershipMap {
    pub fn set_owner(&mut self, buffer_id: BufferId, window_id: WindowId, pane_id: PaneId) {
        self.focus_order.retain(|&pane| pane != (window_id, pane_id));
        self.focus_order.push((window_id, pane_id));
        self.owners.insert(buffer_id, (window_id, pane_id));
    }

    /// Keep the current owner while it still shows the buffer. Otherwise prefer
    /// the most recently focused survivor, then a never-focused restored pane.
    pub fn reconcile(&mut self, buffer_id: BufferId, viewers: &[(WindowId, PaneId)]) {
        if self.owner(buffer_id).is_some_and(|owner| viewers.contains(&owner)) {
            return;
        }
        let next = self.focus_order.iter().rev().find(|pane| viewers.contains(pane))
            .or_else(|| viewers.first());
        if let Some(&pane) = next {
            self.owners.insert(buffer_id, pane);
        } else {
            self.owners.remove(&buffer_id);
        }
    }

    pub fn owner(&self, buffer_id: BufferId) -> Option<(WindowId, PaneId)> {
        self.owners.get(&buffer_id).copied()
    }

    pub fn is_owner(&self, buffer_id: BufferId, window_id: WindowId, pane_id: PaneId) -> bool {
        self.owners.get(&buffer_id) == Some(&(window_id, pane_id))
    }

    pub fn remove_window(&mut self, window_id: WindowId) {
        self.focus_order.retain(|&(w, _)| w != window_id);
        self.owners.retain(|_, (w, _)| *w != window_id);
    }

    pub fn remove_pane(&mut self, window_id: WindowId, pane_id: PaneId) {
        self.focus_order.retain(|&pane| pane != (window_id, pane_id));
        self.owners
            .retain(|_, (w, p)| !(*w == window_id && *p == pane_id));
    }

    pub fn remove_buffer(&mut self, buffer_id: BufferId) {
        self.owners.remove(&buffer_id);
    }
}
