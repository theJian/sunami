use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;

use sunami_proto::{
    BufferId, BufferLifecycle, InputMode, PaneContentSnapshot, PaneId, PaneRenderSnapshot,
    PromptRenderSnapshot, StatusBarSnapshot, WindowRenderSnapshot,
};
use unicode_width::UnicodeWidthChar;

use crate::kitty_gfx::{
    PlacementRect, encode_delete_placement, encode_replace_crop, encode_shm_transmit_and_place,
};

#[derive(Debug, Clone)]
pub struct CachedBufferFrame {
    pub shm_name: String,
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
#[derive(Debug, Default)]
pub struct TuiRenderer {
    frames: HashMap<BufferId, CachedBufferFrame>,
    placed_panes: HashMap<PaneId, PlacedPaneState>,
    last_snapshot: Option<WindowRenderSnapshot>,
}

impl TuiRenderer {
    pub fn on_frame_ready(&mut self, buffer_id: BufferId, shm_name: String, width_px: u32, height_px: u32, seq: u64) {
        self.frames.insert(
            buffer_id,
            CachedBufferFrame {
                shm_name,
                width_px,
                height_px,
                seq,
            },
        );
    }

    pub fn last_snapshot(&self) -> Option<&WindowRenderSnapshot> {
        self.last_snapshot.as_ref()
    }

    /// Renders a full window update wrapped in Synchronized Output (`CSI ? 2026 h/l`).
    pub fn render(&mut self, snap: &WindowRenderSnapshot) -> String {
        self.last_snapshot = Some(snap.clone());
        let mut out = String::with_capacity(8192);
        out.push_str("\x1b[?2026h");

        // 1. Delete placements for panes that disappeared, switched to internal, or have 0 visible rows.
        let mut live_web_panes = HashSet::new();
        for p in &snap.panes {
            if let PaneContentSnapshot::Web { .. } = p.content
                && p.visible_rows > 0
                && p.crop_height_px > 0
            {
                live_web_panes.insert(p.pane_id);
            }
        }
        let stale_panes: Vec<PaneId> = self
            .placed_panes
            .keys()
            .copied()
            .filter(|pid| !live_web_panes.contains(pid))
            .collect();
        for pid in stale_panes {
            self.placed_panes.remove(&pid);
            let id = pid.0 as u32;
            out.push_str(&encode_delete_placement(id, id));
        }

        // 2. Clear text grid cells (keeping graphics placements cleanly managed).
        for row in 0..snap.rows {
            let _ = write!(out, "\x1b[{};1H\x1b[2K", row + 1);
        }

        // 3. Draw 1-cell split borders (focused border highlighted in cyan).
        for b in &snap.borders {
            let color = if b.focused { "\x1b[38;5;45m" } else { "\x1b[38;5;240m" };
            let _ = write!(out, "\x1b[{};{}H{}{}\x1b[0m", b.row + 1, b.col + 1, color, b.ch);
        }

        // 4. Render each pane (Kitty placement or pure-Rust internal/crash cells).
        for p in &snap.panes {
            self.render_pane(p, &mut out);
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

                let Some(frame) = self.frames.get(buffer_id) else {
                    let msg = match lifecycle {
                        BufferLifecycle::Loading | BufferLifecycle::Unloaded => "Loading page...",
                        BufferLifecycle::Suspended => "Buffer suspended (waking...)",
                        _ => "Waiting for frame...",
                    };
                    render_centered_text(pane, &[msg.to_string()], "\x1b[38;5;245m", out);
                    return;
                };

                let id = pane.pane_id.0 as u32;
                let rect = PlacementRect {
                    col: pane.cell_rect.col,
                    row: pane.cell_rect.row,
                    cols: pane.cell_rect.cols,
                    rows: pane.visible_rows,
                    img_w: frame.width_px.max(1),
                    img_h: frame.height_px.max(1),
                    crop_h: pane.crop_height_px.max(1),
                    img_id: id,
                    placement_id: id,
                };

                let need_upload = match self.placed_panes.get(&pane.pane_id) {
                    Some(prev) => prev.buffer_id != *buffer_id || prev.seq != frame.seq,
                    None => true,
                };
                if need_upload {
                    out.push_str(&encode_shm_transmit_and_place(&frame.shm_name, rect));
                    self.placed_panes.insert(
                        pane.pane_id,
                        PlacedPaneState {
                            buffer_id: *buffer_id,
                            seq: frame.seq,
                            rect,
                        },
                    );
                } else if self
                    .placed_panes
                    .get(&pane.pane_id)
                    .is_some_and(|prev| prev.rect != rect)
                {
                    out.push_str(&encode_replace_crop(rect));
                    if let Some(st) = self.placed_panes.get_mut(&pane.pane_id) {
                        st.rect = rect;
                    }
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
                            let _ = write!(out, "{clipped}");
                        }
                    }
                }
            }
        }
    }
}

fn render_centered_text(pane: &PaneRenderSnapshot, lines: &[String], color: &str, out: &mut String) {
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

fn render_prompt(term_cols: u16, term_rows: u16, prompt: &PromptRenderSnapshot, out: &mut String) {
    let status_row = term_rows.saturating_sub(1);
    let cand_rows = prompt.candidates.len().max(1) as u16;
    let total_rows = 1 + cand_rows;
    let top_row = status_row.saturating_sub(total_rows);
    let width = usize::from(term_cols);

    // Input header row.
    let header_left = format!(" {} ({}/{}) > {}", prompt.prompt_label, prompt.filtered_candidates, prompt.total_candidates, prompt.input);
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
            let empty_msg = if prompt.candidates.is_empty() {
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
