use std::collections::BTreeMap;

use anyhow::Result;
use sunami_proto::{
    BufferId, EngineInputEvent, MouseButton, MouseEvent, MouseEventKind, PaneId, PixelRect,
    RuntimeGen, ViewportSpec, WindowId,
};

use super::{AppEffect, BrowserApp, EngineAdapter, PaneTarget, PromptOutcome, WindowState};
use crate::buffer::WebBuffer;
use crate::pane::map_mouse_to_viewport;
use crate::prompt::{PromptActionKind, PromptCandidate, PromptKind, PromptSession};

const SCROLL_ROWS: isize = 3;

pub(super) fn page_menu(
    buffer_id: BufferId,
    runtime_gen: RuntimeGen,
    link: String,
    selection: String,
    editable: bool,
) -> PromptSession {
    let mut items = Vec::new();
    let mut add = |id: &str, label: &str, value: &str| {
        items.push(PromptCandidate {
            id: id.into(),
            primary: label.into(),
            secondary: if id == "open-link" {
                value.into()
            } else {
                String::new()
            },
            source_label: "Page".into(),
            hint_code: None,
            payload: value.into(),
        });
    };
    if !selection.is_empty() {
        add("copy-selection", "Copy selection", &selection);
    }
    if editable {
        add("paste", "Paste", "");
    }
    if !link.is_empty() {
        if url::Url::parse(&link).is_ok_and(|url| matches!(url.scheme(), "http" | "https")) {
            add("open-link", "Open link in background", &link);
        }
        add("copy-link", "Copy link address", &link);
    }
    add("copy-url", "Copy page address", "");
    add("history-backwards", "Back", "");
    add("history-forwards", "Forward", "");
    add("reload-current-buffer", "Reload", "");
    PromptSession::new(
        PromptKind::PageMenu {
            buffer_id,
            runtime_gen,
        },
        "Page menu",
        "",
        items,
        PromptActionKind::PageMenu,
        vec![],
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Page {
    pane: PaneId,
    buffer: BufferId,
    generation: RuntimeGen,
}

#[derive(Debug, Default)]
pub(super) struct Pointer {
    pub(super) resizing_inspector: bool,
    page: Option<Page>,
    pressed: Vec<MouseButton>,
    internal_row: Option<(PaneId, usize)>,
    pub(super) position: Option<(u32, u32)>,
    pub(super) dirty: bool,
    displayed: Option<String>,
}

impl Pointer {
    pub(super) fn over_page(&self, buffer: BufferId, generation: RuntimeGen) -> bool {
        self.page
            .is_some_and(|page| page.buffer == buffer && page.generation == generation)
    }

    fn change_shape(&mut self, shape: &str) -> Option<String> {
        if self.displayed.as_deref().unwrap_or("default") == shape {
            return None;
        }
        self.displayed = Some(shape.to_owned());
        self.displayed.clone()
    }
}

impl WindowState {
    fn inspector_divider(&self, x: u32, y: u32) -> Option<(&'static str, f32)> {
        let pair = self.inspector?;
        let page = self.pane_tree.root.find_leaf(pair.page_pane)?.cell_rect;
        let host = self.pane_tree.root.find_leaf(pair.host_pane)?.cell_rect;
        if host.cols == 0 || host.rows == 0 {
            return None;
        }

        let col = x / u32::from(self.cell_w.max(1));
        let row = y / u32::from(self.cell_h.max(1));
        let right = host.col > page.col;
        if !self.pointer.resizing_inspector {
            const RESIZE_EDGE_PX: u32 = 3;
            let on_divider = if right {
                let edge = u32::from(host.col) * u32::from(self.cell_w);
                (edge..edge + RESIZE_EDGE_PX).contains(&x)
                    && (host.row..host.row + host.rows).contains(&(row as u16))
            } else {
                let edge = u32::from(host.row) * u32::from(self.cell_h);
                (edge..edge + RESIZE_EDGE_PX).contains(&y)
                    && (host.col..host.col + host.cols).contains(&(col as u16))
            };
            if !on_divider { return None; }
        }

        let (cursor, before, usable) = if right {
            ("ew-resize", col.saturating_sub(page.col.into()), page.cols + host.cols)
        } else {
            ("ns-resize", row.saturating_sub(page.row.into()), page.rows + host.rows)
        };
        let fraction = u32::from(usable).saturating_sub(before) as f32 / f32::from(usable);
        let bounds = super::devtools::FRACTIONS;
        Some((cursor, fraction.clamp(*bounds.start(), *bounds.end())))
    }

    fn hovered_page(
        &self,
        buffers: &BTreeMap<BufferId, WebBuffer>,
    ) -> Option<(Page, PixelRect, MouseEvent)> {
        let (x_px, y_px) = self.pointer.position?;
        if self.prompt.is_some() || self.pointer.resizing_inspector || self.inspector_divider(x_px, y_px).is_some() {
            return None;
        }
        let pane = self.pane_tree.pane_at_pixel(x_px, y_px)?;
        let PaneTarget::WebBuffer(buffer) = pane.target else {
            return None;
        };
        let page = Page {
            pane: pane.id,
            buffer,
            generation: buffers.get(&buffer)?.active_runtime?,
        };
        let hover = MouseEvent {
            kind: MouseEventKind::Move,
            button: MouseButton::None,
            x_px,
            y_px,
            modifiers: Default::default(),
            delta_x: 0,
            delta_y: 0,
        };
        Some((page, pane.pixel_rect, hover))
    }

    fn ui_cursor(&self) -> &'static str {
        if self.prompt.is_none() && let Some((x, y)) = self.pointer.position
            && let Some((cursor, _)) = self.inspector_divider(x, y) {
            return cursor;
        }
        let (Some(prompt), Some((_, y))) = (&self.prompt, self.pointer.position) else {
            return "default";
        };
        let row = y / u32::from(self.cell_h.max(1));
        let status = u32::from(self.rows.saturating_sub(1));
        let top = status.saturating_sub(u32::from(prompt.desired_rows()));
        if row == top && prompt.is_editable() {
            "text"
        } else if row > top
            && row < status
            && (prompt.alt_actions_active || !prompt.filtered.is_empty())
        {
            "hand"
        } else {
            "default"
        }
    }
}

impl<E: EngineAdapter> BrowserApp<E> {
    pub(super) async fn run_page_menu_item(
        &mut self,
        window_id: WindowId,
        buffer: BufferId,
        generation: RuntimeGen,
        item: &PromptCandidate,
    ) -> Result<Vec<AppEffect>> {
        let mut effects = Vec::new();
        let value = item.payload.as_str().unwrap_or_default();
        match item.id.as_str() {
            "copy-selection" | "copy-link" => {
                self.copy_to_clipboard(window_id, value.into(), &mut effects);
                self.set_echo(window_id, "Copied to clipboard");
            }
            "open-link" => {
                let context = self.buffers[&buffer].context.clone();
                return Ok(self
                    .open_urls_at(None, vec![value.into()], context)
                    .await?
                    .1);
            }
            "paste" => {
                let text = self.read_clipboard();
                self.engine.insert_text(buffer, generation, &text).await?;
            }
            command => {
                let target = self.focused_command_target(window_id);
                return self.execute_command_effects(target, command, &[]).await;
            }
        }
        Ok(effects)
    }

    pub(super) async fn leave_page(&mut self, window_id: WindowId) {
        if let Some(win) = self.windows.get_mut(&window_id) {
            let pointer = &mut win.pointer;
            pointer.dirty = true;
            pointer.resizing_inspector = false;
            pointer.pressed.clear();
            pointer.internal_row = None;
            if let Some(page) = pointer.page.take() {
                let _ = self
                    .engine
                    .send_input(page.buffer, page.generation, EngineInputEvent::MouseLeave)
                    .await;
            }
        }
    }

    /// Chromium only reports its own cursor changes. Recheck the target after
    /// terminal layout changes too, even when the physical pointer stays still.
    pub async fn sync_pointers(&mut self) -> Vec<(WindowId, String)> {
        let mut changes = Vec::new();
        for (&id, win) in &mut self.windows {
            if !std::mem::take(&mut win.pointer.dirty) || !win.mouse_enabled {
                continue;
            }
            if win.pointer.pressed.is_empty() {
                let target = win.hovered_page(&self.buffers);
                if target.map(|(page, ..)| page) != win.pointer.page {
                    if let Some(old) = win.pointer.page.take() {
                        let _ = self
                            .engine
                            .send_input(old.buffer, old.generation, EngineInputEvent::MouseLeave)
                            .await;
                    }
                    if let Some((page, rect, hover)) = target {
                        let view = self.applied_viewports.get(&page.buffer);
                        let mouse = map_mouse_to_viewport(
                            hover,
                            rect,
                            viewport_for_page(view, rect, win.dpr),
                        );
                        let input = EngineInputEvent::Mouse { mouse };
                        if self
                            .engine
                            .send_input(page.buffer, page.generation, input)
                            .await
                            .is_ok()
                        {
                            win.pointer.page = Some(page);
                        }
                    }
                }
            }

            let shape = match win.pointer.page {
                Some(page) => self
                    .buffers
                    .get(&page.buffer)
                    .filter(|buf| buf.accept_event(page.generation))
                    .map_or("default", |buf| buf.cursor.as_str()),
                None => win.ui_cursor(),
            };
            if let Some(cursor) = win.pointer.change_shape(shape) {
                changes.push((id, cursor));
            }
        }
        changes
    }

    pub async fn handle_mouse_input(
        &mut self,
        window_id: WindowId,
        mouse: MouseEvent,
    ) -> Result<Vec<AppEffect>> {
        use MouseEventKind::{Down, Drag, Move, Up, Wheel};

        let Some(win) = self.windows.get_mut(&window_id) else {
            return Ok(vec![]);
        };
        if !win.mouse_enabled {
            return Ok(vec![]);
        }

        let mut effects = Vec::new();
        if mouse.kind == Down {
            win.pending_chord.clear();
            if win.echo_message.take().is_some() {
                effects.push(AppEffect::RenderWindow(window_id));
            }
        }
        let row = mouse.y_px / u32::from(win.cell_h.max(1));
        let status_row = u32::from(win.rows.saturating_sub(1));
        let scroll = match mouse.button {
            MouseButton::WheelUp => -SCROLL_ROWS,
            MouseButton::WheelDown => SCROLL_ROWS,
            _ => 0,
        };
        if win.pointer.resizing_inspector {
            win.pointer.position = Some((mouse.x_px, mouse.y_px));
            win.pointer.dirty = true;
            if mouse.kind == Drag && mouse.button == MouseButton::Left
                && let Some((_, fraction)) = win.inspector_divider(mouse.x_px, mouse.y_px)
                && let Some(pair) = win.inspector
                && let Some(host) = win.pane_tree.root.find_leaf_mut(pair.host_pane)
            {
                host.inspector_fraction = Some(fraction);
                win.compute_layout();
                effects.push(AppEffect::RenderWindow(window_id));
                self.reconcile_visibility_and_painting().await?;
            } else if matches!(mouse.kind, Up | Move | Down) {
                win.pointer.resizing_inspector = false;
                if mouse.kind == Up && mouse.button == MouseButton::Left {
                    self.save_inspector_layout(window_id);
                    effects.push(AppEffect::RenderWindow(window_id));
                }
            }
            return Ok(effects);
        }
        if mouse.kind == Down && mouse.button == MouseButton::Left && win.pointer.pressed.is_empty()
            && win.prompt.is_none() && win.inspector_divider(mouse.x_px, mouse.y_px).is_some()
        {
            self.leave_page(window_id).await;
            let pointer = &mut self.windows.get_mut(&window_id).unwrap().pointer;
            pointer.position = Some((mouse.x_px, mouse.y_px));
            pointer.resizing_inspector = true;
            return Ok(effects);
        }
        let hit = win.pane_tree.pane_at_pixel(mouse.x_px, mouse.y_px);
        let capture = win.pointer.page.filter(|_| !win.pointer.pressed.is_empty());
        if !matches!(mouse.kind, Drag | Up) || capture.is_some() {
            win.pointer.position = Some((mouse.x_px, mouse.y_px));
            win.pointer.dirty |= win.prompt.is_some() || mouse.kind == Up;
        }
        if let Some(page) = capture
            && (mouse.kind == Move
                || mouse.kind == Up && hit.is_none_or(|p| p.id != page.pane)
                || win
                    .pane_tree
                    .root
                    .find_leaf(page.pane)
                    .is_none_or(|p| p.target != PaneTarget::WebBuffer(page.buffer))
                || self
                    .buffers
                    .get(&page.buffer)
                    .and_then(|b| b.active_runtime)
                    != Some(page.generation))
        {
            self.leave_page(window_id).await;
            return Ok(effects);
        }

        if capture.is_none()
            && let Some(prompt) = &mut win.prompt
        {
            let top = status_row.saturating_sub(u32::from(prompt.desired_rows()));
            if row >= top && row < status_row {
                if mouse.kind == Wheel && scroll != 0 {
                    prompt.scroll_rows(scroll);
                    effects.push(AppEffect::RenderWindow(window_id));
                } else if row > top
                    && let Some(outcome) =
                        prompt.mouse_on_row((row - top - 1) as usize, mouse.kind, mouse.button)
                {
                    return self.process_prompt_outcome(window_id, outcome).await;
                }
                return Ok(effects);
            }
            if mouse.kind == Down
                && (prompt.kind.page_owner().is_none()
                    || matches!(prompt.kind, PromptKind::PageMenu { .. }))
            {
                return self
                    .process_prompt_outcome(window_id, PromptOutcome::Cancelled)
                    .await;
            }
            if mouse.kind != Wheel || prompt.kind.page_owner().is_some() {
                return Ok(effects);
            }
        }

        // A drag belongs to its original page, even across a divider or over the status bar.
        let pane = match capture {
            Some(page) => win.pane_tree.root.find_leaf(page.pane),
            None if mouse.kind == Move && win.inspector_divider(mouse.x_px, mouse.y_px).is_some() => None,
            None => hit,
        };
        let Some(pane) = pane else {
            self.leave_page(window_id).await;
            if row == status_row && mouse.kind == Down && mouse.button == MouseButton::Left {
                let target = self.focused_command_target(window_id);
                return self
                    .execute_command_effects(target, "set-url-prefill", &[])
                    .await;
            }
            return Ok(effects);
        };
        let pane_id = pane.id;
        let target = pane.target.clone();
        let pane_px = pane.pixel_rect;
        let cell_h = win.cell_h.max(1);
        let dpr = win.dpr;
        if matches!(target, PaneTarget::WebBuffer(_))
            && matches!(mouse.kind, Drag | Up)
            && !win.pointer.pressed.contains(&mouse.button)
        {
            return Ok(effects);
        }
        if win.pointer.page.is_some_and(|page| {
            page.pane != pane_id || target != PaneTarget::WebBuffer(page.buffer)
        }) {
            self.leave_page(window_id).await;
        }

        if mouse.kind == Down
            && let Some(win) = self.windows.get_mut(&window_id)
            && (win.pane_tree.focused_pane != pane_id
                || matches!(target, PaneTarget::WebBuffer(id)
                    if !self.viewport_owners.is_owner(id, window_id, pane_id)))
        {
            win.pane_tree.focused_pane = pane_id;
            if let PaneTarget::WebBuffer(bid) = target {
                win.record_buffer_focus(bid);
                self.viewport_owners.set_owner(bid, window_id, pane_id);
                self.ensure_pane_buffer_awake(window_id, pane_id).await?;
            }
            effects.push(AppEffect::RenderWindow(window_id));
        }

        match target {
            PaneTarget::WebBuffer(bid) => {
                let Some(generation) = self.buffers.get(&bid).and_then(|b| b.active_runtime) else {
                    return Ok(effects);
                };
                let pointer = &mut self.windows.get_mut(&window_id).unwrap().pointer;
                let page = Page {
                    pane: pane_id,
                    buffer: bid,
                    generation,
                };
                pointer.dirty |= pointer.page != Some(page);
                pointer.page = Some(page);
                if mouse.kind == Down && !pointer.pressed.contains(&mouse.button) {
                    pointer.pressed.push(mouse.button);
                } else if mouse.kind == Up {
                    pointer.pressed.retain(|b| *b != mouse.button);
                }
                let viewport = viewport_for_page(self.applied_viewports.get(&bid), pane_px, dpr);
                let mouse = map_mouse_to_viewport(mouse, pane_px, viewport);
                self.engine
                    .send_input(bid, generation, EngineInputEvent::Mouse { mouse })
                    .await?;
            }
            PaneTarget::InternalBuffer(_) => {
                if mouse.kind == Wheel && scroll != 0 {
                    self.move_internal_row(window_id, pane_id, scroll, true);
                    effects.push(AppEffect::RenderWindow(window_id));
                } else if matches!(mouse.kind, Down | Up) && mouse.button == MouseButton::Left {
                    let line = (mouse.y_px - pane_px.y) / u32::from(cell_h);
                    let win = self.windows.get_mut(&window_id).unwrap();
                    let leaf = win.pane_tree.focused_leaf_mut();
                    let hit = (line > 0 && pane_id == leaf.id)
                        .then(|| (pane_id, leaf.internal_scroll + line as usize - 1));
                    if mouse.kind == Down {
                        win.pointer.internal_row = hit;
                    } else if win.pointer.internal_row.take() == hit
                        && let Some((_, index)) = hit
                    {
                        leaf.internal_selected = index;
                        self.activate_internal_row(window_id, "internal-activate", &mut effects)
                            .await?;
                        self.clamp_internal_selection(window_id);
                        effects.push(AppEffect::RenderWindow(window_id));
                    }
                }
            }
        }
        Ok(effects)
    }
}

fn viewport_for_page(
    state: Option<&super::ViewportState>,
    rect: PixelRect,
    dpr: f64,
) -> ViewportSpec {
    state
        .and_then(|s| s.owner.map(|(_, _, spec)| spec))
        .unwrap_or(ViewportSpec {
            width_px: rect.width,
            height_px: rect.height,
            dpr,
        })
}
