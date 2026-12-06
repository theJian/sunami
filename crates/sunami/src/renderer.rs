use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;

use sunami_proto::{
    BufferId, BufferLifecycle, InputMode, PaneContentSnapshot, PaneId, PaneRenderSnapshot,
    PromptRenderSnapshot, StatusBarSnapshot, WindowRenderSnapshot,
};
use unicode_width::UnicodeWidthChar;

use crate::kitty_gfx::{KittyTransmitter, PlacementRect, unlink_shm_best_effort};
use crate::terminal::TerminalCapabilities;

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
    frames: HashMap<BufferId, CachedBufferFrame>,
    uploaded_seq: HashMap<BufferId, u64>,
    placed_panes: HashMap<PaneId, PlacedPaneState>,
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
        Self {
            transmitter: KittyTransmitter::new(caps),
            frames: HashMap::new(),
            uploaded_seq: HashMap::new(),
            placed_panes: HashMap::new(),
            last_term_size: None,
            prev_prompt_rows: None,
            prev_border_coords: HashSet::new(),
            last_snapshot: None,
            acked_frames: Vec::new(),
        }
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
            let was_uploaded = self.uploaded_seq.get(&buffer_id).copied() == Some(old.seq);
            if !was_uploaded {
                unlink_shm_best_effort(&old.shm_name);
                self.acked_frames.push((buffer_id, old.seq, old.shm_name));
            }
        }
    }

    pub fn take_acked_frames(&mut self) -> Vec<(BufferId, u64, String)> {
        std::mem::take(&mut self.acked_frames)
    }

    pub fn last_snapshot(&self) -> Option<&WindowRenderSnapshot> {
        self.last_snapshot.as_ref()
    }

    /// Fast path for steady-state video/scroll frames: emits ONLY synchronized Kitty graphics
    /// updates for visible pane(s) displaying `buffer_id`, with zero `\x1b[2K` or chrome redraw.
    pub fn render_frame_update(&mut self, buffer_id: BufferId) -> Option<String> {
        let panes = self.last_snapshot.as_ref()?.panes.clone();
        let target_panes: Vec<PaneRenderSnapshot> = panes
            .into_iter()
            .filter(|p| {
                matches!(
                    &p.content,
                    PaneContentSnapshot::Web {
                        buffer_id: bid,
                        lifecycle,
                        ..
                    } if *bid == buffer_id
                        && !matches!(lifecycle, BufferLifecycle::Crashed { .. })
                        && p.visible_rows > 0
                        && p.crop_height_px > 0
                )
            })
            .collect();
        if target_panes.is_empty() {
            return None;
        }
        self.frames.get(&buffer_id)?;

        let mut out = String::with_capacity(1024);
        out.push_str("\x1b[?2026h");
        let body_start = out.len();
        for pane in &target_panes {
            self.render_web_pane_frame(pane, buffer_id, &mut out);
        }
        if out.len() == body_start {
            return None;
        }
        out.push_str("\x1b[?2026l");
        Some(out)
    }

    /// Renders a full window state update wrapped in Synchronized Output (`CSI ? 2026 h/l`).
    pub fn render(&mut self, snap: &WindowRenderSnapshot) -> String {
        self.last_snapshot = Some(snap.clone());
        let mut out = String::with_capacity(8192);
        out.push_str("\x1b[?2026h");

        // 0. If terminal grid resized, clear whole screen cleanly and drop old GPU image state.
        let term_size = (snap.cols, snap.rows);
        if self.last_term_size.is_some_and(|prev| prev != term_size) {
            let old_ids: Vec<BufferId> = self.uploaded_seq.drain().collect::<Vec<_>>()
                .into_iter()
                .map(|(bid, seq)| {
                    if self.frames.get(&bid).is_some_and(|f| f.seq == seq) {
                        self.frames.remove(&bid);
                    }
                    bid
                })
                .collect();
            for bid in old_ids {
                out.push_str(&self.transmitter.delete_image(bid.0 as u32));
            }
            self.placed_panes.clear();
            self.prev_border_coords.clear();
            self.prev_prompt_rows = None;
            out.push_str("\x1b[2J");
        }
        self.last_term_size = Some(term_size);

        // 1. Delete placements for panes that disappeared, switched buffers, switched to internal,
        // or now have 0 visible rows; free GPU images (`d=I`) once no pane displays that buffer.
        let mut live_web_targets: HashMap<PaneId, BufferId> = HashMap::new();
        for p in &snap.panes {
            if let PaneContentSnapshot::Web {
                buffer_id,
                lifecycle,
                ..
            } = &p.content
                && !matches!(lifecycle, BufferLifecycle::Crashed { .. })
                && p.visible_rows > 0
                && p.crop_height_px > 0
                && self.frames.contains_key(buffer_id)
            {
                live_web_targets.insert(p.pane_id, *buffer_id);
            }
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
            if let Some(prev) = self.placed_panes.remove(&pid) {
                out.push_str(
                    &self
                        .transmitter
                        .delete_placement(prev.buffer_id.0 as u32, pid.0 as u32),
                );
                cleared_rects.push(prev.rect);
            }
        }

        let live_bufs: HashSet<BufferId> = self
            .placed_panes
            .values()
            .map(|st| st.buffer_id)
            .chain(live_web_targets.values().copied())
            .collect();
        let unused_bufs: Vec<BufferId> = self
            .uploaded_seq
            .keys()
            .copied()
            .filter(|bid| !live_bufs.contains(bid))
            .collect();
        for bid in unused_bufs {
            if let Some(seq) = self.uploaded_seq.remove(&bid) {
                out.push_str(&self.transmitter.delete_image(bid.0 as u32));
                if self.frames.get(&bid).is_some_and(|f| f.seq == seq) {
                    self.frames.remove(&bid);
                }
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
            let _ = write!(out, "\x1b[{};{}H{}{}\x1b[0m", b.row + 1, b.col + 1, color, b.ch);
        }

        // 5. Render bottom-docked Prompt Buffer above the 1-row global status bar.
        if let Some(prompt) = &snap.prompt {
            render_prompt(snap.cols, snap.rows, prompt, &mut out);
        }

        // 6. Render global 1-row bottom status/echo bar.
        render_status_bar(snap.cols, snap.rows, &snap.status_bar, &mut out);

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
            img_id: buffer_id.0 as u32,
            placement_id: pane.pane_id.0 as u32,
        };

        let prev_state = self.placed_panes.get(&pane.pane_id).cloned();
        let geometry_changed = prev_state.as_ref().is_some_and(|prev| {
            prev.rect.col != rect.col
                || prev.rect.row != rect.row
                || prev.rect.cols != rect.cols
        });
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
            }
        }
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

fn render_prompt(term_cols: u16, term_rows: u16, prompt: &PromptRenderSnapshot, out: &mut String) {
    let (top_row, status_row) = prompt_row_range(term_rows, prompt);
    let cand_rows = status_row.saturating_sub(top_row + 1);
    let width = usize::from(term_cols);

    // Input header row.
    let header_left = format!(
        " {} ({}/{}) > {}",
        prompt.prompt_label, prompt.filtered_candidates, prompt.total_candidates, prompt.input
    );
    let header_right = "[Tab:mark M-o:action Esc:cancel]";
    let right_w = display_width(header_right);
    let left_budget = width.saturating_sub(right_w + 1);
    let left_clipped = truncate_width(&header_left, left_budget);
    let pad = width.saturating_sub(display_width(&left_clipped) + right_w);
    let _ = write!(
        out,
        "\x1b[{};1H\x1b[38;5;255;48;5;236m{}{}{}\x1b[0m",
        top_row + 1,
        left_clipped,
        " ".repeat(pad),
        header_right
    );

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
                let _ = write!(out, "\x1b[38;5;232;48;5;153m{:<w$}\x1b[0m", clipped, w = width);
            } else {
                let _ = write!(out, "\x1b[48;5;234m{:<w$}\x1b[0m", clipped, w = width);
            }
        } else {
            let empty_msg = if prompt.candidates.is_empty() && i == 0 {
                "  (no matches - Enter submits raw input)"
            } else {
                ""
            };
            let clipped = truncate_width(empty_msg, width);
            let _ = write!(out, "\x1b[38;5;244;48;5;234m{:<w$}\x1b[0m", clipped, w = width);
        }
    }
}

fn render_status_bar(term_cols: u16, term_rows: u16, st: &StatusBarSnapshot, out: &mut String) {
    let row = term_rows.max(1);
    let width = usize::from(term_cols);
    let mode_color = match st.input_mode {
        InputMode::Normal => "\x1b[38;5;232;48;5;114m",
        InputMode::Insert => "\x1b[38;5;232;48;5;221m",
        InputMode::Passthrough => "\x1b[38;5;255;48;5;161m",
        InputMode::Prompt => "\x1b[38;5;232;48;5;117m",
        InputMode::Hint => "\x1b[38;5;232;48;5;214m",
    };

    let spin = if st.loading {
        format!(" ⟳{}%", st.progress_pct)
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

    let mode_pill = format!(" {} ", st.input_mode.label());
    let ctx_pill = format!(" [{}]{}{} ", st.context_badge, ssh_warn, spin);
    let reserved = display_width(&mode_pill) + display_width(&ctx_pill) + display_width(&right);
    let center_clipped = truncate_width(&center, width.saturating_sub(reserved));
    let pad = width.saturating_sub(reserved + display_width(&center_clipped));

    let _ = write!(
        out,
        "\x1b[{row};1H{mode_color}{mode_pill}\x1b[38;5;252;48;5;236m{ctx_pill}{center_clipped}{}\x1b[38;5;250;48;5;238m{right}\x1b[0m",
        " ".repeat(pad)
    );
}

fn display_width(s: &str) -> usize {
    s.chars().map(|c| c.width().unwrap_or(0)).sum()
}

fn truncate_width(s: &str, max_w: usize) -> String {
    let mut out = String::new();
    let mut used = 0usize;
    for ch in s.chars() {
        let w = ch.width().unwrap_or(0);
        if used + w > max_w {
            break;
        }
        out.push(ch);
        used += w;
    }
    out
}
