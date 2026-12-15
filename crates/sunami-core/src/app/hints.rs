use super::*;
use sunami_proto::{HintItem, KeyCode};

const MAX_HINT_QUERIES: usize = 8;
const MAX_TYPEAHEAD: usize = 64;

#[derive(Debug, Clone)]
pub struct HintQuery {
    pub buffer: BufferId,
    pub generation: RuntimeGen,
    pub characters: String,
}

pub(super) struct PendingHints {
    window: WindowId,
    pane: PaneId,
    generation: RuntimeGen,
    new_tab: bool,
    copy_only: bool,
    cancelled: bool,
    keys: Vec<KeyEvent>,
}

pub(super) enum Input<'a> {
    Key(&'a KeyEvent),
    Text(&'a str),
}

impl<E: EngineAdapter> BrowserApp<E> {
    pub(super) fn start_hint_prompt(
        &mut self,
        window: WindowId,
        buffer: BufferId,
        new_tab: bool,
        copy_only: bool,
        effects: &mut Vec<AppEffect>,
    ) {
        let Some(generation) = self.buffers.get(&buffer).and_then(|b| b.active_runtime) else {
            return;
        };
        // The preload owns one set of badges per page. Keep its slot until even a
        // cancelled request settles so its cleanup cannot erase a newer overlay.
        if self.pending_hints.len() >= MAX_HINT_QUERIES
            || self.pending_hints.contains_key(&buffer)
            || self.windows.values().any(|w| {
                matches!(w.prompt.as_ref().map(|p| &p.kind),
                Some(PromptKind::FollowHint { buffer_id, .. }) if *buffer_id == buffer)
            })
        {
            self.set_echo(window, "Hint lookup busy");
            return;
        }
        self.pending_hints.insert(
            buffer,
            PendingHints {
                window,
                pane: self.windows[&window].pane_tree.focused_pane,
                generation,
                new_tab,
                copy_only,
                cancelled: false,
                keys: Vec::new(),
            },
        );
        effects.push(AppEffect::QueryHints(HintQuery {
            buffer,
            generation,
            characters: self.config.hints.characters.clone(),
        }));
    }

    pub(super) fn invalidate_hints(&mut self, buffer: BufferId, generation: RuntimeGen) {
        if let Some(job) = self.pending_hints.get_mut(&buffer)
            && job.generation == generation
        {
            job.cancelled = true;
        }
    }

    pub(super) fn cancel_window_hints(&mut self, window: WindowId) {
        for job in self
            .pending_hints
            .values_mut()
            .filter(|job| job.window == window)
        {
            job.cancelled = true;
        }
    }

    pub fn invalidate_inactive_hints(&mut self) {
        for (buffer, job) in &mut self.pending_hints {
            job.cancelled |= !self.windows.get(&job.window).is_some_and(|w| {
                w.pane_tree.focused_pane == job.pane
                    && w.prompt.is_none()
                    && w.pane_tree.focused_leaf().target == PaneTarget::WebBuffer(*buffer)
            }) || !self
                .buffers
                .get(buffer)
                .is_some_and(|b| b.accept_event(job.generation));
        }
    }

    pub(super) fn queue_hint_input(&mut self, window: WindowId, input: Input<'_>) -> bool {
        let Some(job) = self
            .pending_hints
            .values_mut()
            .find(|p| p.window == window && !p.cancelled)
        else {
            return false;
        };
        match input {
            Input::Key(key) if key.kind == KeyEventKind::Release => {}
            Input::Key(key) if key.code == KeyCode::Escape => job.cancelled = true,
            Input::Key(key) if job.keys.len() < MAX_TYPEAHEAD => job.keys.push(key.clone()),
            Input::Text(text) if job.keys.len() + text.len() <= MAX_TYPEAHEAD => {
                job.keys.extend(text.chars().map(|c| KeyEvent {
                    code: KeyCode::Char(c),
                    kind: KeyEventKind::Press,
                    modifiers: Default::default(),
                    text: Some(c.to_string()),
                }));
            }
            _ => job.cancelled = true,
        }
        true
    }

    pub async fn finish_hint_query(
        &mut self,
        query: HintQuery,
        result: Result<Vec<HintItem>>,
    ) -> Result<Vec<AppEffect>> {
        self.invalidate_inactive_hints();
        let Some(job) = self.pending_hints.remove(&query.buffer) else {
            return Ok(vec![]);
        };
        if job.cancelled || result.is_err() {
            let _ = self
                .engine
                .clear_hints(query.buffer, query.generation)
                .await;
            if job.cancelled {
                return Ok(vec![]);
            }
        }
        let mut effects = vec![AppEffect::RenderWindow(job.window)];
        match result {
            Err(err) => self.set_echo(job.window, format!("Hint lookup failed: {err}")),
            Ok(items) if items.is_empty() => self.set_echo(job.window, "No visible links to hint"),
            Ok(items) => {
                self.show_hint_prompt(job.window, query.buffer, job.new_tab, job.copy_only, items);
                for key in job.keys {
                    if !matches!(self.windows.get(&job.window).and_then(|w| w.prompt.as_ref()).map(|p| &p.kind),
                        Some(PromptKind::FollowHint { buffer_id, .. }) if *buffer_id == query.buffer)
                    {
                        break;
                    }
                    effects.extend(self.handle_prompt_key(job.window, key).await?);
                }
            }
        }
        Ok(effects)
    }
}
