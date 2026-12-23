use super::*;

const DEFAULT_FRACTION: f32 = 0.4;

#[derive(Clone, Copy, Debug)]
pub(super) struct Pair {
    probe_started: Option<std::time::Instant>,
    pub host: BufferId,
    pub target: BufferId,
    pub generation: RuntimeGen,
    pub page_pane: PaneId,
    pub host_pane: PaneId,
}

impl<E: EngineAdapter> BrowserApp<E> {
    pub(super) async fn dock_inspector(&mut self, wid: WindowId, axis: SplitAxis) -> Result<()> {
        let Some(pair) = self.focused_pair(wid) else {
            self.set_echo(wid, "Focus DevTools or its inspected page first");
            return Ok(());
        };
        let win = self.windows.get_mut(&wid).unwrap();
        win.pointer.resizing_inspector = false;
        anyhow::ensure!(
            win.pane_tree
                .root
                .set_pair_axis(pair.page_pane, pair.host_pane, axis),
            "DevTools panes are no longer paired"
        );
        win.compute_layout();
        self.reconcile_visibility_and_painting().await
    }

    pub(super) async fn toggle_devtools(
        &mut self,
        wid: WindowId,
        target: Option<BufferId>,
    ) -> Result<()> {
        if self.windows[&wid].inspector.is_some() {
            self.close_inspector(wid).await?;
            return self.reconcile_visibility_and_painting().await;
        }
        let Some((target, generation, context)) = target.and_then(|id| {
            let page = self.buffers.get(&id)?;
            Some((id, page.active_runtime?, page.context.clone()))
        }) else {
            self.set_echo(wid, "No DevTools target available");
            return Ok(());
        };
        if self.windows.values().any(|w| {
            w.inspector.is_some_and(|p| {
                p.host == target || (p.target == target && p.generation == generation)
            })
        }) {
            self.set_echo(wid, "Page already inspected");
            return Ok(());
        }

        let host = self.alloc_buffer_id();
        let mut buffer = WebBuffer::new(
            host,
            context,
            "DevTools",
            vec![],
            Utc::now().timestamp(),
            self.default_input_mode(),
        );
        buffer.is_devtools = true;
        let runtime_gen = buffer.begin_load();
        let win = &self.windows[&wid];
        let page_pane = win.pane_tree.focused_pane;
        let rect = win.pane_tree.focused_leaf().pixel_rect;
        let request = sunami_proto::InspectorSpec {
            buffer_id: host,
            runtime_gen,
            target_id: target,
            target_gen: generation,
            viewport: ViewportSpec {
                width_px: rect.width.max(320),
                height_px: ((rect.height as f32 * DEFAULT_FRACTION).round() as u32).max(240),
                dpr: win.dpr,
            },
            gpu_osr: self.config.general.gpu_osr,
            max_fps: self.config.general.max_fps,
        };
        if let Err(error) = self.engine.create_devtools(request).await {
            self.set_echo(wid, format!("Cannot inspect page: {error}"));
            return Ok(());
        }

        buffer.update_load_state(runtime_gen, false, 100);
        self.buffers.insert(host, buffer);
        let host_pane = self.alloc_pane_id();
        let win = self.windows.get_mut(&wid).unwrap();
        win.inspector = Some(Pair {
            probe_started: Some(std::time::Instant::now()),
            host,
            target,
            generation,
            page_pane,
            host_pane,
        });
        win.pane_tree
            .split(SplitAxis::Vertical, host_pane, PaneTarget::WebBuffer(host));
        win.pane_tree.focused_leaf_mut().inspector_fraction = Some(DEFAULT_FRACTION);
        win.compute_layout();
        self.viewport_owners.set_owner(host, wid, host_pane);
        if let Err(error) = self.reconcile_visibility_and_painting().await {
            self.close_inspector(wid).await?;
            self.set_echo(wid, format!("Cannot display DevTools: {error}"));
            self.reconcile_visibility_and_painting().await?;
        }
        Ok(())
    }

    /// Host IDs are unique per open, even when the same page is inspected twice.
    pub fn take_theme_probe(&mut self, wid: WindowId, host: BufferId) -> Option<RuntimeGen> {
        let pair = self.windows.get_mut(&wid)?.inspector.as_mut()?;
        if pair.host != host
            || pair.probe_started.take()?.elapsed() > std::time::Duration::from_millis(250)
        {
            return None;
        }
        self.buffers.get(&host)?.active_runtime
    }

    pub(super) fn focused_pair(&self, wid: WindowId) -> Option<Pair> {
        let win = self.windows.get(&wid)?;
        win.inspector
            .filter(|p| [p.page_pane, p.host_pane].contains(&win.pane_tree.focused_pane))
    }

    pub(super) async fn retire_inspector(
        &mut self,
        id: BufferId,
        generation: Option<RuntimeGen>,
    ) -> Result<Option<WindowId>> {
        let owner = self.windows.iter().find_map(|(&wid, w)| {
            let pair = w.inspector?;
            let matches = (id == pair.target && generation.is_none_or(|g| g == pair.generation))
                || (id == pair.host
                    && generation.is_none_or(|g| self.buffers[&id].accept_event(g)));
            matches.then_some(wid)
        });
        if let Some(wid) = owner {
            self.close_inspector(wid).await?;
        }
        Ok(owner)
    }

    pub(super) async fn close_inspector(&mut self, wid: WindowId) -> Result<()> {
        let Some(win) = self.windows.get_mut(&wid) else {
            return Ok(());
        };
        let prior = win.pane_tree.focused_pane;
        let Some(pair) = win.inspector.take() else {
            return Ok(());
        };
        win.pointer.resizing_inspector = false;
        if win.pane_tree.root.find_leaf(pair.host_pane).is_some() {
            win.pane_tree.focused_pane = pair.host_pane;
            win.pane_tree.close_focused();
        }
        if prior != pair.host_pane && prior != pair.page_pane {
            win.pane_tree.focused_pane = prior;
        } else if win.pane_tree.root.find_leaf(pair.page_pane).is_some() {
            win.pane_tree.focused_pane = pair.page_pane;
            win.record_buffer_focus(pair.target);
            self.viewport_owners
                .set_owner(pair.target, wid, pair.page_pane);
        }
        win.compute_layout();
        win.buffer_focus_history.retain(|id| *id != pair.host);
        self.viewport_owners.remove_buffer(pair.host);
        self.applied_viewports.remove(&pair.host);
        if let Some(generation) = self
            .buffers
            .remove(&pair.host)
            .and_then(|b| b.active_runtime)
        {
            if !self.engine_recovering {
                self.engine.destroy_runtime(pair.host, generation).await?;
            }
        }
        Ok(())
    }
}
