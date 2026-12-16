use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;

use sunami_proto::{
    BufferId, BufferLifecycle, InputMode, PaneContentSnapshot, PaneId, PaneRenderSnapshot,
    PixelRect, PromptRenderSnapshot, WindowRenderSnapshot,
};
use tokio::time::Instant;
use unicode_width::UnicodeWidthChar;

use crate::kitty_gfx::{
    KittyTransmitter, PatchRect, PlacementRect, unlink_shm_best_effort,
};
use crate::progress::PageProgress;
use crate::terminal::TerminalCapabilities;

const PATCH_ID_BASE: u32 = 100_000;
const PATCH_POOL_SIZE: usize = 64;
const INITIAL_PATCH_Z: i32 = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Refresh {
    OnReveal,
    Pending,
    Requested,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct LivePatch {
    id: u32,
    rect: PixelRect,
    z: i32,
    placed_crop_h: Option<u32>,
}

#[derive(Debug, Clone)]
pub struct CachedBufferFrame {
    pub shm_name: String,
    pub byte_len: usize,
    pub width_px: u32,
    pub height_px: u32,
    pub seq: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PlacedPaneState {
    buffer_id: BufferId,
    seq: u64,
    rect: PlacementRect,
}

/// Synchronized-output minimalist single-bar compositor for Kitty TUI + Web viewports.
#[derive(Debug)]
pub struct TuiRenderer {
    transmitter: KittyTransmitter,
    progress: PageProgress,
    cell_w: u16,
    cell_h: u16,
    frames: HashMap<BufferId, CachedBufferFrame>,
    uploaded_seq: HashMap<BufferId, u64>,
    base_ids: HashMap<BufferId, u32>,
    refresh: HashMap<BufferId, Refresh>,
    placed_panes: HashMap<PaneId, PlacedPaneState>,
    pane_patches: HashMap<PaneId, Vec<LivePatch>>,
    next_patch_z: i32,
    next_patch_id: u32,
    last_term_size: Option<(u16, u16)>,
    prev_prompt_rows: Option<(u16, u16)>,
    prev_border_coords: HashSet<(u16, u16)>,
    last_snapshot: Option<WindowRenderSnapshot>,
    acked_frames: Vec<(BufferId, u64, String)>,
}

impl Default for TuiRenderer {
    fn default() -> Self {
        Self::new(TerminalCapabilities::default())
    }
}

impl TuiRenderer {
    pub fn new(caps: TerminalCapabilities) -> Self {
        Self::with_cell_size(caps, (10, 20))
    }

    pub fn with_cell_size(caps: TerminalCapabilities, cell_px: (u16, u16)) -> Self {
        Self {
            transmitter: KittyTransmitter::new(caps),
            progress: PageProgress::default(),
            cell_w: cell_px.0.max(1),
            cell_h: cell_px.1.max(1),
            frames: HashMap::new(),
            uploaded_seq: HashMap::new(),
            base_ids: HashMap::new(),
            refresh: HashMap::new(),
            placed_panes: HashMap::new(),
            pane_patches: HashMap::new(),
            next_patch_z: INITIAL_PATCH_Z,
            next_patch_id: PATCH_ID_BASE,
            last_term_size: None,
            prev_prompt_rows: None,
            prev_border_coords: HashSet::new(),
            last_snapshot: None,
            acked_frames: Vec::new(),
        }
    }

    pub fn set_cell_size(&mut self, cell_w: u16, cell_h: u16) {
        self.cell_w = cell_w.max(1);
        self.cell_h = cell_h.max(1);
    }

    pub fn on_frame_ready(
        &mut self,
        buffer_id: BufferId,
        shm_name: String,
        byte_len: usize,
        width_px: u32,
        height_px: u32,
        seq: u64,
    ) {
        if let Some(old) = self.frames.insert(
            buffer_id,
            CachedBufferFrame {
                shm_name,
                byte_len,
                width_px,
                height_px,
                seq,
            },
        ) {
            // A restarted worker can reuse sequence numbers for new full frames.
            let was_uploaded = self.uploaded_seq.remove(&buffer_id) == Some(old.seq);
            if !was_uploaded {
                unlink_shm_best_effort(&old.shm_name);
                self.acked_frames.push((buffer_id, old.seq, old.shm_name));
            }
        }
    }

    pub fn take_acked_frames(&mut self) -> Vec<(BufferId, u64, String)> {
        std::mem::take(&mut self.acked_frames)
    }

    /// An ack releases the transport slot. Only a new base lets us apply deltas again.
    pub fn take_refresh_requests(&mut self) -> Vec<BufferId> {
        let mut pending = Vec::new();
        for (&bid, state) in &mut self.refresh {
            if *state == Refresh::Pending {
                pending.push(bid);
                *state = Refresh::Requested;
            }
        }
        pending
    }

    fn discard_unuploaded(&mut self, bid: BufferId) {
        if !self.uploaded_seq.contains_key(&bid)
            && let Some(frame) = self.frames.remove(&bid)
        {
            unlink_shm_best_effort(&frame.shm_name);
            self.acked_frames.push((bid, frame.seq, frame.shm_name));
        }
    }

    // Kitty IDs are terminal-wide. Buffer IDs can exceed u32 or fall in the
    // range reserved for overlays, so never cast them to image IDs.
    fn base_id(&mut self, bid: BufferId) -> u32 {
        if let Some(&id) = self.base_ids.get(&bid) {
            return id;
        }
        let id = (1..PATCH_ID_BASE)
            .find(|id| !self.base_ids.values().any(|used| used == id))
            .expect("more simultaneous web panes than available base image IDs");
        self.base_ids.insert(bid, id);
        id
    }

    pub fn last_snapshot(&self) -> Option<&WindowRenderSnapshot> {
        self.last_snapshot.as_ref()
    }

    pub fn progress_deadline(&self) -> Option<Instant> {
        self.progress.deadline()
    }

    pub fn render_progress(&mut self, now: Instant) -> Option<String> {
        let snap = self.last_snapshot.as_ref()?;
        let previous = self.progress.shown();
        let mut out = String::new();
        self.progress.tick(now, &mut out);
        if snap.status_bar.loading && previous != self.progress.shown() {
            render_status_bar(snap, self.progress.shown(), &mut out);
        }
        (!out.is_empty()).then_some(out)
    }

    /// Appends Kitty graphics sequences for visible pane(s) displaying `buffer_id`
    /// without emitting synchronized-output delimiters.
    pub fn render_full_frame_into(&mut self, buffer_id: BufferId, out: &mut String) -> bool {
        let Some(snap) = self.last_snapshot.as_ref() else {
            self.discard_unuploaded(buffer_id);
            self.refresh.insert(buffer_id, Refresh::OnReveal);
            return false;
        };
        let target_panes: Vec<PaneRenderSnapshot> = snap
            .panes
            .iter()
            .filter(|p| visible_buffer(p) == Some(buffer_id))
            .cloned()
            .collect();
        if target_panes.is_empty() {
            self.discard_unuploaded(buffer_id);
            self.refresh.insert(buffer_id, Refresh::OnReveal);
            return false;
        }
        let body_start = out.len();
        for pane in &target_panes {
            self.render_web_pane_frame(pane, buffer_id, out);
        }
        out.len() > body_start
    }

    /// Emits a dirty-rect Kitty patch overlay for a single visible 1:1 web pane displaying
    /// `buffer_id`, reusing contained patches and keeping GPU base frames intact.
    #[allow(clippy::too_many_arguments)]
    pub fn render_patch_into(
        &mut self,
        buffer_id: BufferId,
        shm_name: String,
        byte_len: usize,
        full_w: u32,
        full_h: u32,
        dirty_rect: PixelRect,
        seq: u64,
        out: &mut String,
    ) -> bool {
        let reject = |this: &mut Self, shm: String| {
            unlink_shm_best_effort(&shm);
            this.acked_frames.push((buffer_id, seq, shm));
            this.refresh.entry(buffer_id).or_insert(Refresh::Pending);
            false
        };

        if self.refresh.contains_key(&buffer_id) {
            return reject(self, shm_name);
        }
        let Some(snap) = self.last_snapshot.as_ref() else {
            return reject(self, shm_name);
        };
        let mut targets = snap.panes.iter().filter(|p| visible_buffer(p) == Some(buffer_id));
        let Some(pane) = targets.next() else {
            self.refresh.insert(buffer_id, Refresh::OnReveal);
            return reject(self, shm_name);
        };
        if targets.next().is_some() {
            return reject(self, shm_name);
        }

        let Some(placed) = self.placed_panes.get(&pane.pane_id) else {
            return reject(self, shm_name);
        };
        if placed.buffer_id != buffer_id
            || placed.rect.img_w != full_w
            || placed.rect.img_h != full_h
            || !placed.rect.is_native()
            || dirty_rect.width == 0
            || dirty_rect.height == 0
            || dirty_rect.width > full_w.saturating_sub(dirty_rect.x)
            || dirty_rect.height > full_h.saturating_sub(dirty_rect.y)
            || dirty_rect.y >= pane.crop_height_px
        {
            return reject(self, shm_name);
        }

        let crop_h = dirty_rect.height.min(pane.crop_height_px - dirty_rect.y);
        if crop_h == 0 {
            return reject(self, shm_name);
        }

        let patches = self.pane_patches.entry(pane.pane_id).or_default();
        let contained: Vec<usize> = patches
            .iter()
            .enumerate()
            .filter_map(|(idx, p)| rect_contains(dirty_rect, p.rect).then_some(idx))
            .collect();
        let (id, replacing) = if let Some(&first_idx) = contained.first() {
            let keep_id = patches[first_idx].id;
            let was_placed = patches[first_idx].placed_crop_h.is_some();
            for &idx in contained.iter().skip(1) {
                out.push_str(&self.transmitter.delete_image(patches[idx].id));
            }
            for &idx in contained.iter().rev() {
                patches.remove(idx);
            }
            (keep_id, was_placed)
        } else if patches.len() < PATCH_POOL_SIZE {
            while self.pane_patches.values().flatten().any(|p| p.id == self.next_patch_id) {
                self.next_patch_id = self.next_patch_id.checked_add(1).unwrap_or(PATCH_ID_BASE);
            }
            let free_id = self.next_patch_id;
            self.next_patch_id = free_id.checked_add(1).unwrap_or(PATCH_ID_BASE);
            (free_id, false)
        } else {
            // Evicting a still-visible patch would resurrect stale pixels.
            return reject(self, shm_name);
        };

        let z = self.next_patch_z;
        self.next_patch_z = self.next_patch_z.saturating_add(1);
        let pr = patch_rect_for(self.cell_w, self.cell_h, pane, dirty_rect, crop_h, id, z);
        let emitted = self
            .transmitter
            .transmit_patch(&shm_name, byte_len, pr, replacing);
        if emitted.is_empty() {
            return reject(self, shm_name);
        }

        out.push_str(&emitted);
        self.pane_patches.entry(pane.pane_id).or_default().push(LivePatch {
            id,
            rect: dirty_rect,
            z,
            placed_crop_h: Some(crop_h),
        });
        self.acked_frames.push((buffer_id, seq, shm_name));
        true
    }

    /// Fast path for steady-state video/scroll frames: emits ONLY synchronized Kitty graphics
    /// updates for visible pane(s) displaying `buffer_id`, with zero `\x1b[2K` or chrome redraw.
    pub fn render_frame_update(&mut self, buffer_id: BufferId) -> Option<String> {
        let mut out = String::with_capacity(1024);
        out.push_str("\x1b[?2026h");
        if !self.render_full_frame_into(buffer_id, &mut out) {
            return None;
        }
        out.push_str("\x1b[?2026l");
        Some(out)
    }

    fn clear_pane_patches(&mut self, pane_id: PaneId, out: &mut String) {
        if let Some(patches) = self.pane_patches.remove(&pane_id) {
            for p in patches {
                out.push_str(&self.transmitter.delete_image(p.id));
            }
        }
        if self.pane_patches.is_empty() {
            self.next_patch_z = INITIAL_PATCH_Z;
            self.next_patch_id = PATCH_ID_BASE;
        }
    }

    fn clear_all_patches(&mut self, out: &mut String) {
        for (_, patches) in self.pane_patches.drain() {
            for p in patches {
                out.push_str(&self.transmitter.delete_image(p.id));
            }
        }
        self.next_patch_z = INITIAL_PATCH_Z;
        self.next_patch_id = PATCH_ID_BASE;
    }

    fn sync_pane_patch_crops(&mut self, pane: &PaneRenderSnapshot, out: &mut String) {
        let Some(patches) = self.pane_patches.get_mut(&pane.pane_id) else {
            return;
        };
        for p in patches.iter_mut() {
            let new_crop = (p.rect.y < pane.crop_height_px)
                .then(|| p.rect.height.min(pane.crop_height_px - p.rect.y))
                .filter(|&h| h > 0);
            if new_crop == p.placed_crop_h {
                continue;
            }
            match new_crop {
                None => {
                    if p.placed_crop_h.is_some() {
                        out.push_str(&self.transmitter.delete_placement(p.id, 1));
                        p.placed_crop_h = None;
                    }
                }
                Some(crop_h) => {
                    let pr = patch_rect_for(self.cell_w, self.cell_h, pane, p.rect, crop_h, p.id, p.z);
                    out.push_str(
                        &self
                            .transmitter
                            .place_patch(pr, p.placed_crop_h.is_some()),
                    );
                    p.placed_crop_h = Some(crop_h);
                }
            }
        }
    }

    /// Renders a full window state update wrapped in Synchronized Output (`CSI ? 2026 h/l`).
    pub fn render(&mut self, snap: &WindowRenderSnapshot) -> String {
        self.last_snapshot = Some(snap.clone());
        let mut out = String::with_capacity(8192);
        out.push_str("\x1b[?2026h");

        // 0. Resize placements, retaining uploaded bases. A scaled viewer's
        // resize does not cause a Chromium repaint.
        let term_size = (snap.cols, snap.rows);
        if self.last_term_size.is_some_and(|prev| prev != term_size) {
            for (pid, state) in self.placed_panes.drain() {
                if self.pane_patches.contains_key(&pid) {
                    self.refresh.entry(state.buffer_id).or_insert(Refresh::Pending);
                }
                out.push_str(&self.transmitter.delete_placement(state.rect.img_id, state.rect.placement_id));
            }
            self.clear_all_patches(&mut out);
            self.prev_border_coords.clear();
            self.prev_prompt_rows = None;
            out.push_str("\x1b[2J");
        }
        self.last_term_size = Some(term_size);

        // 1. Delete placements for panes that disappeared, switched buffers, switched to internal,
        // or now have 0 visible rows; free GPU images (`d=I`) once no pane displays that buffer.
        let visible: HashSet<_> = snap.panes.iter().filter_map(visible_buffer).collect();
        let mut live_web_targets = HashMap::new();
        self.refresh.retain(|bid, _| visible.contains(bid));
        for pane in &snap.panes {
            if let Some(bid) = visible_buffer(pane) {
                if self.refresh.get(&bid) == Some(&Refresh::OnReveal) {
                    self.refresh.insert(bid, Refresh::Pending);
                }
                if self.frames.contains_key(&bid) {
                    live_web_targets.insert(pane.pane_id, bid);
                }
            } else if let PaneContentSnapshot::Web { buffer_id, ref lifecycle, .. } = pane.content
                && !matches!(lifecycle, BufferLifecycle::Crashed { .. })
                && !visible.contains(&buffer_id)
            {
                self.refresh.insert(buffer_id, Refresh::OnReveal);
            }
        }
        let hidden: Vec<_> = self.frames.keys().copied().filter(|b| !visible.contains(b)).collect();
        for bid in hidden {
            self.discard_unuploaded(bid);
        }

        let stale_panes: Vec<PaneId> = self
            .placed_panes
            .iter()
            .filter_map(|(&pid, st)| {
                let matches_live = live_web_targets.get(&pid).copied() == Some(st.buffer_id);
                (!matches_live).then_some(pid)
            })
            .collect();
        let mut cleared_rects: Vec<PlacementRect> = Vec::new();
        for pid in stale_panes {
            self.clear_pane_patches(pid, &mut out);
            if let Some(prev) = self.placed_panes.remove(&pid) {
                out.push_str(
                    &self
                        .transmitter
                        .delete_placement(prev.rect.img_id, prev.rect.placement_id),
                );
                cleared_rects.push(prev.rect);
            }
        }

        let unused_bufs: Vec<BufferId> = self
            .base_ids
            .keys()
            .copied()
            .filter(|bid| !visible.contains(bid))
            .collect();
        for bid in unused_bufs {
            self.uploaded_seq.remove(&bid);
            self.frames.remove(&bid);
            if let Some(img_id) = self.base_ids.remove(&bid) {
                out.push_str(&self.transmitter.delete_image(img_id));
            }
        }

        // 2. Clear vacated prompt rows & removed border cells WITHOUT wiping live Web pane cells.
        let cur_prompt_rows = snap
            .prompt
            .as_ref()
            .map(|p| prompt_row_range(snap.rows, p));
        if let Some((old_top, old_end)) = self.prev_prompt_rows {
            for r in old_top..old_end {
                let covered_by_new_prompt =
                    cur_prompt_rows.is_some_and(|(nt, ne)| r >= nt && r < ne);
                if !covered_by_new_prompt {
                    let _ = write!(out, "\x1b[{};1H\x1b[2K", r + 1);
                }
            }
        }
        self.prev_prompt_rows = cur_prompt_rows;

        let new_border_coords: HashSet<(u16, u16)> =
            snap.borders.iter().map(|b| (b.col, b.row)).collect();
        for &(col, row) in &self.prev_border_coords {
            if !new_border_coords.contains(&(col, row)) {
                let _ = write!(out, "\x1b[{};{}H ", row + 1, col + 1);
            }
        }
        self.prev_border_coords = new_border_coords;

        // If a pane shrunk or moved horizontally before another pane expanded over old cells,
        // clear newly exposed geometry cleanly for panes that disappeared.
        for rect in cleared_rects {
            if !snap.panes.iter().any(|p| p.pane_id.0 as u32 == rect.placement_id) {
                clear_cell_rect(rect.col, rect.row, rect.cols, rect.rows, &mut out);
            }
        }

        // 3. Render each pane (Kitty placement or space-padded pure-Rust internal/loading cells).
        for p in &snap.panes {
            self.render_pane(p, &mut out);
        }

        // 4. Draw 1-cell split borders (focused border highlighted in cyan).
        for b in &snap.borders {
            let color = if b.focused { "\x1b[38;5;45m" } else { "\x1b[38;5;240m" };
            let _ = write!(out, "\x1b[{};{}H{}{}\x1b[0m", b.row + 1, b.col + 1, color, plain_cell(b.ch));
        }

        // 5. Render bottom-docked Prompt Buffer above the 1-row global status bar.
        if let Some(prompt) = &snap.prompt {
            render_prompt(snap.cols, snap.rows, prompt, &mut out);
        }

        // 6. Render global 1-row bottom status/echo bar.
        if self.transmitter.capabilities().native_progress() {
            self.progress.update(snap, Instant::now(), &mut out);
        }
        render_status_bar(snap, self.progress.shown(), &mut out);

        out.push_str("\x1b[?2026l");
        out
    }

    fn render_pane(&mut self, pane: &PaneRenderSnapshot, out: &mut String) {
        if pane.visible_rows == 0 || pane.cell_rect.cols == 0 {
            return;
        }
        match &pane.content {
            PaneContentSnapshot::Web {
                buffer_id,
                lifecycle,
                crash_reason,
                ..
            } => {
                if let BufferLifecycle::Crashed { .. } = lifecycle {
                    let msg = crash_reason.as_deref().unwrap_or("renderer crashed");
                    let lines = [
                        "Renderer crashed".to_string(),
                        msg.to_string(),
                        "Press [r] to reload or [d] to close buffer".to_string(),
                    ];
                    render_centered_text(pane, &lines, "\x1b[38;5;203m", out);
                    return;
                }

                if self.frames.contains_key(buffer_id) {
                    self.render_web_pane_frame(pane, *buffer_id, out);
                } else {
                    let msg = match lifecycle {
                        BufferLifecycle::Loading | BufferLifecycle::Unloaded => "Loading page...",
                        BufferLifecycle::Suspended => "Buffer suspended (waking...)",
                        _ => "Waiting for frame...",
                    };
                    render_centered_text(pane, &[msg.to_string()], "\x1b[38;5;245m", out);
                }
            }
            PaneContentSnapshot::Internal(internal) => {
                let width = usize::from(pane.cell_rect.cols);
                let header = format!(" {} ", internal.title);
                let header_clipped = truncate_width(&header, width);
                let _ = write!(
                    out,
                    "\x1b[{};{}H\x1b[1;38;5;232;48;5;110m{:<w$}\x1b[0m",
                    pane.cell_rect.row + 1,
                    pane.cell_rect.col + 1,
                    header_clipped,
                    w = width
                );

                let body_rows = usize::from(pane.visible_rows.saturating_sub(1));
                for idx in 0..body_rows {
                    let line_idx = internal.scroll_offset + idx;
                    let row_num = pane.cell_rect.row + 1 + idx as u16;
                    let _ = write!(out, "\x1b[{};{}H", row_num + 1, pane.cell_rect.col + 1);
                    if let Some(line) = internal.lines.get(line_idx) {
                        let clipped = truncate_width(line, width);
                        if line_idx == internal.selected_line {
                            let _ = write!(
                                out,
                                "\x1b[38;5;232;48;5;250m{:<w$}\x1b[0m",
                                clipped,
                                w = width
                            );
                        } else {
                            let _ = write!(out, "{:<w$}", clipped, w = width);
                        }
                    } else {
                        let _ = write!(out, "{:<w$}", "", w = width);
                    }
                }
            }
        }
    }

    fn render_web_pane_frame(
        &mut self,
        pane: &PaneRenderSnapshot,
        buffer_id: BufferId,
        out: &mut String,
    ) {
        if pane.visible_rows == 0 || pane.cell_rect.cols == 0 || pane.crop_height_px == 0 {
            return;
        }
        let Some(frame) = self.frames.get(&buffer_id).cloned() else {
            return;
        };

        let crop_h = if pane.full_pixel_rect.height > 0
            && pane.crop_height_px < pane.full_pixel_rect.height
        {
            ((u64::from(frame.height_px) * u64::from(pane.crop_height_px))
                / u64::from(pane.full_pixel_rect.height))
            .clamp(1, u64::from(frame.height_px.max(1))) as u32
        } else {
            frame.height_px.max(1)
        };

        let rect = PlacementRect {
            col: pane.cell_rect.col,
            row: pane.cell_rect.row,
            cols: pane.cell_rect.cols,
            rows: pane.visible_rows,
            img_w: frame.width_px.max(1),
            img_h: frame.height_px.max(1),
            crop_h,
            pane_w_px: pane.full_pixel_rect.width,
            pane_vis_h_px: pane.crop_height_px,
            img_id: self.base_id(buffer_id),
            placement_id: pane.pane_id.0 as u32,
        };

        let prev_state = self.placed_panes.get(&pane.pane_id).cloned();
        let geometry_changed = prev_state.as_ref().is_some_and(|prev| {
            prev.rect.col != rect.col
                || prev.rect.row != rect.row
                || prev.rect.cols != rect.cols
                || prev.rect.pane_w_px != rect.pane_w_px
                || (prev.rect.is_native() && !rect.is_native())
        });
        if geometry_changed {
            if self.pane_patches.contains_key(&pane.pane_id) {
                self.refresh.entry(buffer_id).or_insert(Refresh::Pending);
            }
            self.clear_pane_patches(pane.pane_id, out);
        }
        if prev_state.is_none() || geometry_changed {
            // Erase prior Loading/Internal text or old border glyphs inside this pane before placing image.
            clear_cell_rect(
                pane.cell_rect.col,
                pane.cell_rect.row,
                pane.cell_rect.cols,
                pane.visible_rows,
                out,
            );
        }

        let uploaded_here = self.uploaded_seq.get(&buffer_id).copied() == Some(frame.seq);
        if !uploaded_here {
            self.clear_pane_patches(pane.pane_id, out);
            let replacing = prev_state.is_some();
            let seq = self.transmitter.transmit_and_place(
                &frame.shm_name,
                frame.byte_len,
                rect,
                replacing,
            );
            if !seq.is_empty() {
                out.push_str(&seq);
                self.uploaded_seq.insert(buffer_id, frame.seq);
                self.refresh.remove(&buffer_id);
                self.acked_frames
                    .push((buffer_id, frame.seq, frame.shm_name));
                self.placed_panes.insert(
                    pane.pane_id,
                    PlacedPaneState {
                        buffer_id,
                        seq: frame.seq,
                        rect,
                    },
                );
            } else {
                self.discard_unuploaded(buffer_id);
                // The requested replacement itself can expire in transit.
                self.refresh.insert(buffer_id, Refresh::Pending);
            }
        } else {
            let needs_place = prev_state
                .as_ref()
                .is_none_or(|prev| prev.buffer_id != buffer_id || prev.seq != frame.seq || prev.rect != rect);
            if needs_place {
                let replacing = prev_state.is_some();
                out.push_str(&self.transmitter.place_only(rect, replacing));
                self.placed_panes.insert(
                    pane.pane_id,
                    PlacedPaneState {
                        buffer_id,
                        seq: frame.seq,
                        rect,
                    },
                );
                if !geometry_changed {
                    self.sync_pane_patch_crops(pane, out);
                }
            }
        }
    }
}

fn visible_buffer(pane: &PaneRenderSnapshot) -> Option<BufferId> {
    match &pane.content {
        PaneContentSnapshot::Web { buffer_id, lifecycle, .. }
            if !matches!(lifecycle, BufferLifecycle::Crashed { .. })
                && pane.cell_rect.cols > 0 && pane.visible_rows > 0 && pane.crop_height_px > 0 =>
        {
            Some(*buffer_id)
        }
        _ => None,
    }
}

fn rect_contains(outer: PixelRect, inner: PixelRect) -> bool {
    inner.x >= outer.x
        && inner.y >= outer.y
        && inner.x.saturating_add(inner.width) <= outer.x.saturating_add(outer.width)
        && inner.y.saturating_add(inner.height) <= outer.y.saturating_add(outer.height)
}

fn patch_rect_for(
    cell_w: u16,
    cell_h: u16,
    pane: &PaneRenderSnapshot,
    rect: PixelRect,
    crop_h: u32,
    img_id: u32,
    z: i32,
) -> PatchRect {
    let cw = u32::from(cell_w.max(1));
    let ch = u32::from(cell_h.max(1));
    PatchRect {
        col: pane.cell_rect.col.saturating_add((rect.x / cw) as u16),
        row: pane.cell_rect.row.saturating_add((rect.y / ch) as u16),
        off_x: rect.x % cw,
        off_y: rect.y % ch,
        img_w: rect.width.max(1),
        img_h: rect.height.max(1),
        crop_h: crop_h.max(1),
        img_id,
        z,
    }
}

fn clear_cell_rect(col: u16, row: u16, cols: u16, rows: u16, out: &mut String) {
    if cols == 0 || rows == 0 {
        return;
    }
    let blank = " ".repeat(usize::from(cols));
    for r in row..row.saturating_add(rows) {
        let _ = write!(out, "\x1b[{};{}H{blank}", r + 1, col + 1);
    }
}

fn render_centered_text(pane: &PaneRenderSnapshot, lines: &[String], color: &str, out: &mut String) {
    clear_cell_rect(
        pane.cell_rect.col,
        pane.cell_rect.row,
        pane.cell_rect.cols,
        pane.visible_rows,
        out,
    );
    let mid_row = pane.cell_rect.row + pane.visible_rows / 2;
    let start_row = mid_row.saturating_sub((lines.len() / 2) as u16);
    for (i, line) in lines.iter().enumerate() {
        let row = start_row + i as u16;
        if row >= pane.cell_rect.row + pane.visible_rows {
            break;
        }
        let clipped = truncate_width(line, usize::from(pane.cell_rect.cols));
        let pad = pane
            .cell_rect
            .cols
            .saturating_sub(display_width(&clipped) as u16)
            / 2;
        let _ = write!(
            out,
            "\x1b[{};{}H{}{}\x1b[0m",
            row + 1,
            pane.cell_rect.col + 1 + pad,
            color,
            clipped
        );
    }
}

fn prompt_row_range(term_rows: u16, prompt: &PromptRenderSnapshot) -> (u16, u16) {
    let status_row = term_rows.saturating_sub(1);
    let cand_rows = prompt.candidates.len().max(1) as u16;
    let total_rows = 1 + cand_rows;
    let top_row = status_row.saturating_sub(total_rows);
    (top_row, status_row)
}

// ANSI cyan foreground on the terminal's default background highlights the
// selected candidate, matching the PROMPT badge accent in `render_status_bar`.
const PROMPT_ACCENT_COLOR: u8 = 36;

fn render_prompt_header(top_row: u16, width: usize, prompt: &PromptRenderSnapshot, out: &mut String) {
    if prompt.alt_actions_active {
        // Action menus have no editable field or marking shortcuts.
        let label = truncate_width(&format!(" {} {}", prompt.prompt_label, prompt.input), width);
        let pad = " ".repeat(width - display_width(&label));
        let _ = write!(out, "\x1b[{};1H\x1b[0m{label}{pad}", top_row + 1);
        return;
    }

    let label = format!(
        " {} ({}/{}) > ",
        prompt.prompt_label, prompt.filtered_candidates, prompt.total_candidates
    );
    let (before, after) = prompt.input.split_at(prompt.cursor_pos);
    // The cursor is a byte offset into the original UTF-8 input.
    let before: String = before.chars().map(plain_cell).collect();
    let after: String = after.chars().map(plain_cell).collect();
    let hint = "[Tab:mark M-o:action Esc:cancel]";
    // Keep room for the cursor, even at the end of a long URL.
    let mut after = after.chars();
    let cursor = after
        .next()
        .filter(|ch| ch.width().is_some_and(|w| w > 0 && w <= width))
        .unwrap_or(' ');
    let cursor_width = cursor.width().unwrap_or(1);
    let label = truncate_width(&label, width.saturating_sub(cursor_width));
    let available = width.saturating_sub(display_width(&label));
    let hint = if display_width(&before) + display_width(after.as_str()) + cursor_width + display_width(hint) < available {
        hint
    } else {
        ""
    };
    let mut remaining = available.saturating_sub(display_width(hint) + cursor_width);
    let mut start = before.len();
    for (index, ch) in before.char_indices().rev() {
        let Some(rest) = remaining.checked_sub(ch.width().unwrap_or(0)) else {
            break;
        };
        remaining = rest;
        start = index;
    }
    let tail = truncate_width(after.as_str(), remaining);
    let pad = remaining - display_width(&tail);
    // Draw the cursor in the prompt so Kitty frame updates cannot move it.
    let _ = write!(
        out,
        "\x1b[{};1H\x1b[0m{}{}\x1b[7m{}\x1b[27m{}{}{}",
        top_row + 1,
        label,
        &before[start..],
        cursor,
        tail,
        " ".repeat(pad),
        hint
    );
}

fn render_prompt(term_cols: u16, term_rows: u16, prompt: &PromptRenderSnapshot, out: &mut String) {
    let (top_row, status_row) = prompt_row_range(term_rows, prompt);
    let cand_rows = status_row.saturating_sub(top_row + 1);
    let width = usize::from(term_cols);
    render_prompt_header(top_row, width, prompt, out);

    // Candidate rows.
    for i in 0..cand_rows as usize {
        let row = top_row + 1 + i as u16;
        if row >= status_row {
            break;
        }
        let _ = write!(out, "\x1b[{};1H", row + 1);
        if let Some(c) = prompt.candidates.get(i) {
            let mark = if c.marked { "* " } else { "  " };
            let text = format!("{mark}[{}] {}  {}", c.source_label, c.primary, c.secondary);
            let clipped = truncate_width(&text, width);
            if c.selected {
                let _ = write!(
                    out,
                    "\x1b[0;1;{PROMPT_ACCENT_COLOR}m{:<w$}\x1b[0m",
                    clipped,
                    w = width
                );
            } else {
                let _ = write!(out, "\x1b[0m{:<w$}", clipped, w = width);
            }
        } else {
            let empty_msg = if prompt.candidates.is_empty() && i == 0 {
                "  (no matches - Enter submits raw input)"
            } else {
                ""
            };
            let clipped = truncate_width(empty_msg, width);
            let _ = write!(out, "\x1b[0;2m{:<w$}\x1b[0m", clipped, w = width);
        }
    }
}

fn render_status_bar(snap: &WindowRenderSnapshot, progress: Option<u8>, out: &mut String) {
    let st = &snap.status_bar;
    let row = snap.rows.max(1);
    let width = usize::from(snap.cols);
    // Reverse video puts the terminal's default background on the ANSI accent.
    let mode_color = match st.input_mode {
        InputMode::Normal => 32,      // green
        InputMode::Insert => 33,      // yellow
        InputMode::Passthrough => 35, // magenta
        InputMode::Prompt => 36,      // cyan
        InputMode::Hint => 93,        // bright yellow
    };

    let spin = if st.loading {
        format!(" ⟳{}%", progress.unwrap_or(st.progress_pct))
    } else {
        String::new()
    };
    let ssh_warn = if st.ssh_disconnected {
        " [SSH DISCONNECTED]"
    } else {
        ""
    };
    let modes_str = if st.active_modes.is_empty() {
        String::new()
    } else {
        format!(" [{}]", st.active_modes.join(","))
    };
    let mouse_tag = if st.mouse_enabled { " [M]" } else { "" };
    let right = format!(
        "{modes_str}{mouse_tag} [{}/{}]",
        st.buffer_index, st.buffer_count
    );

    let center = if let Some(echo) = &st.echo_message {
        echo.clone()
    } else if !st.title.is_empty() && st.title != st.url {
        format!("{} — {}", st.title, st.url)
    } else {
        st.url.clone()
    };

    let mode_pill = truncate_width(&format!(" {} ", st.input_mode.label()), width);
    let ctx_pill = truncate_width(
        &format!(" [{}]{}{} ", st.context_badge, ssh_warn, spin),
        width.saturating_sub(display_width(&mode_pill)),
    );
    let right = truncate_width(
        &right,
        width.saturating_sub(display_width(&mode_pill) + display_width(&ctx_pill)),
    );
    let reserved = display_width(&mode_pill) + display_width(&ctx_pill) + display_width(&right);
    let center_clipped = truncate_width(&center, width.saturating_sub(reserved));
    let pad = width.saturating_sub(reserved + display_width(&center_clipped));

    let _ = write!(
        out,
        "\x1b[{row};1H\x1b[0;{mode_color};7m{mode_pill}\x1b[0m{ctx_pill}{center_clipped}{}{right}",
        " ".repeat(pad)
    );
}

fn display_width(s: &str) -> usize {
    s.chars().map(|c| c.width().unwrap_or(0)).sum()
}

fn plain_cell(ch: char) -> char {
    if ch.is_control() { ' ' } else { ch }
}

fn truncate_width(s: &str, max_w: usize) -> String {
    let mut out = String::new();
    let mut used = 0usize;
    for ch in s.chars().map(plain_cell) {
        let w = ch.width().unwrap_or(0);
        if used + w > max_w {
            break;
        }
        out.push(ch);
        used += w;
    }
    out
}
