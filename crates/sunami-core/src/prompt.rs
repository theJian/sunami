use std::collections::HashSet;

use sunami_proto::{
    BufferId, JsDialogKind, KeyCode, KeyEvent, KeyEventKind, MouseButton, MouseEventKind, PromptCandidateSnapshot,
    PromptRenderSnapshot,
};

use crate::fuzzy::fuzzy_score;

/// Supported Prompt Buffer workflows in V1.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PromptKind {
    SetUrl {
        new_buffer: bool,
        background: bool,
    },
    SwitchBuffer,
    ConfirmDeleteBuffer {
        buffer_id: BufferId,
    },
    ExecuteCommand,
    PageMenu {
        buffer_id: BufferId,
        runtime_gen: sunami_proto::RuntimeGen,
    },
    FollowHint {
        buffer_id: BufferId,
        new_tab: bool,
        copy_only: bool,
    },
    JumpToHeading {
        buffer_id: BufferId,
    },
    FindInPage {
        buffer_id: BufferId,
        forward: bool,
    },
    OpenBookmark,
    DeleteBookmark,
    SetBookmark {
        buffer_id: BufferId,
        url: String,
        title: String,
    },
    HistoryForwardsQuery {
        buffer_id: BufferId,
    },
    HistoryAllQuery {
        buffer_id: BufferId,
    },
    FileChooser {
        runtime_gen: sunami_proto::RuntimeGen,
        req_id: u64,
        buffer_id: BufferId,
        multiple: bool,
    },
    PermissionPrompt {
        runtime_gen: sunami_proto::RuntimeGen,
        req_id: u64,
        buffer_id: BufferId,
        origin: String,
        embedder: String,
        permission: String,
    },
    JsDialogPrompt {
        runtime_gen: sunami_proto::RuntimeGen,
        req_id: u64,
        buffer_id: BufferId,
        kind: JsDialogKind,
        message: String,
    },
}

impl PromptKind {
    pub fn page_owner(&self) -> Option<(BufferId, sunami_proto::RuntimeGen)> {
        match self {
            Self::PageMenu { buffer_id, runtime_gen }
            | Self::FileChooser { buffer_id, runtime_gen, .. }
            | Self::JsDialogPrompt { buffer_id, runtime_gen, .. }
            | Self::PermissionPrompt { buffer_id, runtime_gen, .. } => Some((*buffer_id, *runtime_gen)),
            _ => None,
        }
    }
}

/// Actions selectable via `Enter` (default) or `M-o` (alternate actions).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromptActionKind {
    NavigateCurrent,
    OpenNewBuffer { background: bool },
    OpenNewPrivateBuffer,
    OpenInSplit,
    SwitchBuffer,
    SuspendBuffer,
    DeleteBuffer,
    ConfirmDeleteBuffer,
    Cancel,
    RunCommand,
    PageMenu,
    ClickHint { new_tab: bool },
    CopyUrl,
    JumpToHeading,
    JumpToHistoryNode,
    SaveBookmark,
    OpenBookmark,
    DeleteBookmark,
    SubmitFiles,
    SubmitPermission,
    RememberPermission { allow: bool },
    JsDialogAccept,
    JsDialogDismiss,
    FindInPage,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromptActionEntry {
    pub kind: PromptActionKind,
    pub label: String,
}

/// Single candidate row inside a Prompt Buffer source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromptCandidate {
    pub id: String,
    pub primary: String,
    pub secondary: String,
    pub source_label: String,
    pub hint_code: Option<String>,
    pub payload: serde_json::Value,
}

/// Outcome returned after a key/text input event in the Prompt Buffer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PromptOutcome {
    Continue,
    LiveInputChanged(String),
    Execute {
        action: PromptActionKind,
        input: String,
        targets: Vec<PromptCandidate>,
    },
    Cancelled,
}

/// Reference to either a static candidate or the dynamic raw URL input row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FilteredRef {
    RawInput,
    Candidate(usize),
}

/// Interactive multi-source fuzzy Prompt Buffer state.
#[derive(Debug, Clone)]
pub struct PromptSession {
    pub kind: PromptKind,
    pub prompt_label: String,
    pub input: String,
    pub cursor_pos: usize,
    pub candidates: Vec<PromptCandidate>,
    pub filtered: Vec<(FilteredRef, i32)>,
    pub selected_idx: usize,
    pub scroll_offset: usize,
    pressed_row: Option<usize>,
    pub max_rows: u16,
    pub marked_ids: HashSet<String>,
    pub default_action: PromptActionKind,
    pub alt_actions: Vec<PromptActionEntry>,
    pub alt_actions_active: bool,
    pub alt_selected_idx: usize,
    pub auto_follow_hints: bool,
    pub allow_raw_input: bool,
}

impl PromptSession {
    pub fn new(
        kind: PromptKind,
        prompt_label: impl Into<String>,
        initial_input: impl Into<String>,
        candidates: Vec<PromptCandidate>,
        default_action: PromptActionKind,
        alt_actions: Vec<PromptActionEntry>,
    ) -> Self {
        let input = initial_input.into();
        let cursor_pos = input.len();
        let allow_raw_input = matches!(
            kind,
            PromptKind::SetUrl { .. }
                | PromptKind::FindInPage { .. }
                | PromptKind::SetBookmark { .. }
                | PromptKind::JsDialogPrompt { .. }
                | PromptKind::FileChooser { .. }
        );
        let mut session = Self {
            kind,
            prompt_label: prompt_label.into(),
            input,
            cursor_pos,
            candidates,
            filtered: Vec::new(),
            selected_idx: 0,
            scroll_offset: 0,
            pressed_row: None,
            max_rows: 10,
            marked_ids: HashSet::new(),
            default_action,
            alt_actions,
            alt_actions_active: false,
            alt_selected_idx: 0,
            auto_follow_hints: true,
            allow_raw_input,
        };
        session.refilter();
        session
    }

    pub(crate) fn confirm_delete_buffer(buffer_id: BufferId, label: String) -> Self {
        let mut session = Self::new(
            PromptKind::ConfirmDeleteBuffer { buffer_id },
            label,
            "",
            vec![],
            PromptActionKind::Cancel,
            vec![
                PromptActionEntry {
                    kind: PromptActionKind::Cancel,
                    label: "Cancel (n)".into(),
                },
                PromptActionEntry {
                    kind: PromptActionKind::ConfirmDeleteBuffer,
                    label: "Delete (y)".into(),
                },
            ],
        );
        // Start in the action menu so typing and pasting cannot filter out Cancel.
        session.alt_actions_active = true;
        session
    }

    pub fn refilter(&mut self) {
        self.pressed_row = None;
        self.filtered.clear();
        let leading_space = self.input.starts_with(' ');
        for (idx, c) in self.candidates.iter().enumerate() {
            let search_primary = if let Some(code) = &c.hint_code {
                format!("{code} {}", c.primary)
            } else {
                c.primary.clone()
            };
            if let Some(mut score) = fuzzy_score(&self.input, &search_primary, &c.secondary) {
                // Exact/prefix hint code gets strong priority boost during FollowHint
                // unless user prefixed with space to force fuzzy text/URL filtering.
                if let Some(code) = &c.hint_code
                    && !leading_space
                    && !self.input.is_empty()
                {
                    let q = self.input.trim().to_ascii_lowercase();
                    let cl = code.to_ascii_lowercase();
                    if cl == q {
                        score += 5_000;
                    } else if cl.starts_with(&q) {
                        score += 1_500;
                    }
                }
                self.filtered.push((FilteredRef::Candidate(idx), score));
            }
        }
        if !self.input.trim().is_empty() {
            self.filtered.sort_by(|a, b| {
                b.1.cmp(&a.1).then_with(|| match (a.0, b.0) {
                    (FilteredRef::Candidate(ia), FilteredRef::Candidate(ib)) => ia.cmp(&ib),
                    (FilteredRef::RawInput, _) => std::cmp::Ordering::Less,
                    (_, FilteredRef::RawInput) => std::cmp::Ordering::Greater,
                })
            });
        }
        let trimmed = self.input.trim();
        if !trimmed.is_empty()
            && (matches!(self.kind, PromptKind::SetUrl { .. })
                || (matches!(self.kind, PromptKind::FileChooser { .. })
                    && (trimmed.starts_with('/') || trimmed.starts_with('~'))))
        {
            self.filtered.insert(0, (FilteredRef::RawInput, i32::MAX));
        }
        if self.selected_idx >= self.filtered.len() {
            self.selected_idx = 0;
            self.scroll_offset = 0;
        }
        let visible = usize::from(self.max_rows.saturating_sub(2)).max(1);
        self.scroll_offset = self.scroll_offset.min(self.filtered.len().saturating_sub(visible));
    }

    /// Returns hint IDs currently matching the Prompt filter for DOM badge highlighting.
    pub fn matching_hint_ids(&self) -> Vec<u32> {
        self.filtered
            .iter()
            .filter_map(|(r, _)| match r {
                FilteredRef::Candidate(idx) => {
                    self.candidates[*idx].payload.get("hint_id")?.as_u64()
                }
                FilteredRef::RawInput => None,
            })
            .filter_map(|id| u32::try_from(id).ok())
            .collect()
    }

    pub fn insert_text(&mut self, text: &str) -> PromptOutcome {
        if self.alt_actions_active {
            return PromptOutcome::Continue;
        }
        let clean: String = text.chars().filter(|c| !c.is_control()).collect();
        if clean.is_empty() {
            return PromptOutcome::Continue;
        }
        let byte_idx = self.cursor_pos.min(self.input.len());
        self.input.insert_str(byte_idx, &clean);
        self.cursor_pos = byte_idx + clean.len();
        self.refilter();
        self.post_edit_outcome()
    }

    pub fn handle_key(&mut self, key: &KeyEvent) -> PromptOutcome {
        if key.kind == KeyEventKind::Release {
            return PromptOutcome::Continue;
        }
        self.pressed_row = None;
        let confirming_delete = matches!(self.kind, PromptKind::ConfirmDeleteBuffer { .. });

        // Cancel on Esc or C-g.
        if key.code == KeyCode::Escape
            || (key.modifiers.ctrl && key.code == KeyCode::Char('g'))
        {
            if self.alt_actions_active && !confirming_delete {
                self.alt_actions_active = false;
                return PromptOutcome::Continue;
            }
            return PromptOutcome::Cancelled;
        }

        if confirming_delete {
            let mods = key.modifiers;
            if !mods.ctrl && !mods.alt && !mods.meta {
                match key.code {
                    KeyCode::Char('y' | 'Y') => {
                        return self.execute_action(PromptActionKind::ConfirmDeleteBuffer);
                    }
                    KeyCode::Char('n' | 'N') => return PromptOutcome::Cancelled,
                    _ => {}
                }
            }
            return self.handle_alt_action_key(key);
        }

        // Toggle M-o alternate action menu.
        if key.modifiers.alt && key.code == KeyCode::Char('o') && !self.alt_actions.is_empty() {
            self.alt_actions_active = !self.alt_actions_active;
            self.alt_selected_idx = 0;
            return PromptOutcome::Continue;
        }

        if self.alt_actions_active {
            return self.handle_alt_action_key(key);
        }

        match (&key.code, key.modifiers) {
            (KeyCode::Enter, _) => self.execute_action(self.default_action),
            (KeyCode::Tab, m) if !m.shift => {
                self.toggle_mark_current();
                self.move_selection(1);
                PromptOutcome::Continue
            }
            (KeyCode::BackTab, _) | (KeyCode::Tab, _) => {
                self.move_selection(-1);
                self.toggle_mark_current();
                PromptOutcome::Continue
            }
            (KeyCode::Char('a'), m) if m.alt => {
                for (r, _) in &self.filtered {
                    if let FilteredRef::Candidate(idx) = r {
                        self.marked_ids.insert(self.candidates[*idx].id.clone());
                    }
                }
                PromptOutcome::Continue
            }
            (KeyCode::Char('u'), m) if m.alt => {
                self.marked_ids.clear();
                PromptOutcome::Continue
            }
            (KeyCode::Down, _) => {
                self.move_selection(1);
                PromptOutcome::Continue
            }
            (KeyCode::Up, _) => {
                self.move_selection(-1);
                PromptOutcome::Continue
            }
            (KeyCode::Char('n'), m) if m.ctrl => {
                self.move_selection(1);
                PromptOutcome::Continue
            }
            (KeyCode::Char('p'), m) if m.ctrl => {
                self.move_selection(-1);
                PromptOutcome::Continue
            }
            (KeyCode::Backspace, _) => {
                if self.cursor_pos > 0 && self.cursor_pos <= self.input.len() {
                    let prev = prev_char_boundary(&self.input, self.cursor_pos);
                    self.input.drain(prev..self.cursor_pos);
                    self.cursor_pos = prev;
                    self.refilter();
                    return self.post_edit_outcome();
                }
                PromptOutcome::Continue
            }
            (KeyCode::Delete, _) => {
                if self.cursor_pos < self.input.len() {
                    let next = next_char_boundary(&self.input, self.cursor_pos);
                    self.input.drain(self.cursor_pos..next);
                    self.refilter();
                    return self.post_edit_outcome();
                }
                PromptOutcome::Continue
            }
            (KeyCode::Left, _) => {
                self.cursor_pos = prev_char_boundary(&self.input, self.cursor_pos);
                PromptOutcome::Continue
            }
            (KeyCode::Right, _) => {
                self.cursor_pos = next_char_boundary(&self.input, self.cursor_pos);
                PromptOutcome::Continue
            }
            (KeyCode::Home, _) => {
                self.cursor_pos = 0;
                PromptOutcome::Continue
            }
            (KeyCode::End, _) => {
                self.cursor_pos = self.input.len();
                PromptOutcome::Continue
            }
            (KeyCode::Char('a'), m) if m.ctrl => {
                self.cursor_pos = 0;
                PromptOutcome::Continue
            }
            (KeyCode::Char('e'), m) if m.ctrl => {
                self.cursor_pos = self.input.len();
                PromptOutcome::Continue
            }
            (KeyCode::Char('k'), m) if m.ctrl => {
                self.input.truncate(self.cursor_pos);
                self.refilter();
                self.post_edit_outcome()
            }
            (KeyCode::Char('u'), m) if m.ctrl => {
                self.input.clear();
                self.cursor_pos = 0;
                self.refilter();
                self.post_edit_outcome()
            }
            (KeyCode::Space, m) if !m.ctrl && !m.alt => self.insert_text(" "),
            (KeyCode::Char(ch), m) if !m.ctrl && !m.alt && !m.meta => {
                let mut buf = [0u8; 4];
                let s = ch.encode_utf8(&mut buf);
                self.insert_text(s)
            }
            _ => PromptOutcome::Continue,
        }
    }

    fn handle_alt_action_key(&mut self, key: &KeyEvent) -> PromptOutcome {
        match (&key.code, key.modifiers) {
            (KeyCode::Down, _) | (KeyCode::Char('j'), _) => {
                if !self.alt_actions.is_empty() {
                    self.alt_selected_idx = (self.alt_selected_idx + 1) % self.alt_actions.len();
                }
                PromptOutcome::Continue
            }
            (KeyCode::Up, _) | (KeyCode::Char('k'), _) => {
                if !self.alt_actions.is_empty() {
                    self.alt_selected_idx = self
                        .alt_selected_idx
                        .checked_sub(1)
                        .unwrap_or(self.alt_actions.len() - 1);
                }
                PromptOutcome::Continue
            }
            (KeyCode::Char('n'), m) if m.ctrl => {
                if !self.alt_actions.is_empty() {
                    self.alt_selected_idx = (self.alt_selected_idx + 1) % self.alt_actions.len();
                }
                PromptOutcome::Continue
            }
            (KeyCode::Char('p'), m) if m.ctrl => {
                if !self.alt_actions.is_empty() {
                    self.alt_selected_idx = self
                        .alt_selected_idx
                        .checked_sub(1)
                        .unwrap_or(self.alt_actions.len() - 1);
                }
                PromptOutcome::Continue
            }
            (KeyCode::Enter, _) => {
                if let Some(entry) = self.alt_actions.get(self.alt_selected_idx).map(|e| e.kind) {
                    self.execute_action(entry)
                } else {
                    PromptOutcome::Continue
                }
            }
            _ => PromptOutcome::Continue,
        }
    }

    fn post_edit_outcome(&self) -> PromptOutcome {
        if let PromptKind::FollowHint { .. } = self.kind
            && self.auto_follow_hints
            && self.marked_ids.is_empty()
            && !self.input.starts_with(' ')
            && !self.input.trim().is_empty()
        {
            let q = self.input.trim().to_ascii_lowercase();
            let exact: Vec<&PromptCandidate> = self
                .candidates
                .iter()
                .filter(|c| {
                    c.hint_code
                        .as_ref()
                        .is_some_and(|code| code.to_ascii_lowercase() == q)
                })
                .collect();
            let prefix_matches = self
                .candidates
                .iter()
                .filter(|c| {
                    c.hint_code
                        .as_ref()
                        .is_some_and(|code| code.to_ascii_lowercase().starts_with(&q))
                })
                .count();
            if exact.len() == 1 && prefix_matches == 1 {
                return PromptOutcome::Execute {
                    action: self.default_action,
                    input: self.input.clone(),
                    targets: vec![exact[0].clone()],
                };
            }
        }
        PromptOutcome::LiveInputChanged(self.input.clone())
    }

    fn resolve_ref(&self, r: FilteredRef) -> PromptCandidate {
        match r {
            FilteredRef::Candidate(idx) => self.candidates[idx].clone(),
            FilteredRef::RawInput => match self.kind {
                PromptKind::FileChooser { .. } => {
                    let path = self.input.trim();
                    PromptCandidate {
                        id: "__raw_file_input".to_string(),
                        primary: path.to_string(),
                        secondary: "File path".to_string(),
                        source_label: "Path".to_string(),
                        hint_code: None,
                        payload: serde_json::json!({ "path": path }),
                    }
                }
                _ => PromptCandidate {
                    id: "__raw_url_input".to_string(),
                    primary: self.input.clone(),
                    secondary: "Navigate / Search".to_string(),
                    source_label: "URL".to_string(),
                    hint_code: None,
                    payload: serde_json::json!({ "url": self.input }),
                },
            },
        }
    }

    fn toggle_mark_current(&mut self) {
        if let Some((FilteredRef::Candidate(idx), _)) = self.filtered.get(self.selected_idx) {
            let id = self.candidates[*idx].id.clone();
            if !self.marked_ids.insert(id.clone()) {
                self.marked_ids.remove(&id);
            }
        }
    }

    pub(crate) fn mouse_on_row(
        &mut self,
        row: usize,
        kind: MouseEventKind,
        button: MouseButton,
    ) -> Option<PromptOutcome> {
        let index = if self.alt_actions_active { row } else { self.scroll_offset + row };
        let count = if self.alt_actions_active { self.alt_actions.len() } else { self.filtered.len() };
        if index >= count {
            self.pressed_row = None;
            return None;
        }
        if kind == MouseEventKind::Move && matches!(self.kind, PromptKind::PageMenu { .. }) {
            if self.selected_idx != index {
                self.selected_idx = index;
                return Some(PromptOutcome::Continue);
            }
        } else if button == MouseButton::Left {
            match kind {
                MouseEventKind::Down => self.pressed_row = Some(index),
                MouseEventKind::Up if self.pressed_row.take() == Some(index) => {
                    if self.alt_actions_active {
                        return Some(self.execute_action(self.alt_actions[index].kind));
                    }
                    self.selected_idx = index;
                    self.marked_ids.clear();
                    return Some(self.execute_action(self.default_action));
                }
                _ => {}
            }
        }
        None
    }

    pub(crate) fn scroll_rows(&mut self, delta: isize) {
        self.pressed_row = None;
        if self.alt_actions_active {
            self.alt_selected_idx = self.alt_selected_idx.saturating_add_signed(delta)
                .min(self.alt_actions.len().saturating_sub(1));
        } else {
            let visible = usize::from(self.max_rows.saturating_sub(2)).max(1);
            self.scroll_offset = self.scroll_offset.saturating_add_signed(delta)
                .min(self.filtered.len().saturating_sub(visible));
            self.selected_idx = self.selected_idx.saturating_add_signed(delta)
                .min(self.filtered.len().saturating_sub(1));
        }
    }

    fn move_selection(&mut self, delta: isize) {
        if self.filtered.is_empty() {
            self.selected_idx = 0;
            self.scroll_offset = 0;
            return;
        }
        let len = self.filtered.len() as isize;
        let next = (self.selected_idx as isize + delta).rem_euclid(len) as usize;
        self.selected_idx = next;

        let visible_cap = usize::from(self.max_rows.saturating_sub(2)).max(1);
        if self.selected_idx < self.scroll_offset {
            self.scroll_offset = self.selected_idx;
        } else if self.selected_idx >= self.scroll_offset + visible_cap {
            self.scroll_offset = self.selected_idx + 1 - visible_cap;
        }
    }

    fn execute_action(&self, action: PromptActionKind) -> PromptOutcome {
        let targets = if !self.marked_ids.is_empty() {
            self.candidates
                .iter()
                .filter(|c| self.marked_ids.contains(&c.id))
                .cloned()
                .collect()
        } else if let Some((r, _)) = self.filtered.get(self.selected_idx) {
            vec![self.resolve_ref(*r)]
        } else if self.allow_raw_input || matches!(self.kind, PromptKind::ConfirmDeleteBuffer { .. }) {
            vec![]
        } else {
            return PromptOutcome::Continue;
        };

        PromptOutcome::Execute {
            action,
            input: self.input.clone(),
            targets,
        }
    }

    pub fn desired_rows(&self) -> u16 {
        let list_len = if self.alt_actions_active {
            self.alt_actions.len()
        } else {
            self.filtered.len()
        };
        let visible_items = (list_len as u16).min(self.max_rows.saturating_sub(2));
        1 + visible_items.max(1) // input bar + at least 1 row
    }

    pub fn to_snapshot(&self) -> PromptRenderSnapshot {
        let visible_cap = usize::from(self.max_rows.saturating_sub(2)).max(1);
        if self.alt_actions_active {
            let candidates = self
                .alt_actions
                .iter()
                .enumerate()
                .map(|(i, a)| PromptCandidateSnapshot {
                    id: format!("alt_{i}"),
                    primary: a.label.clone(),
                    secondary: String::new(),
                    source_label: "Action".to_string(),
                    marked: false,
                    selected: i == self.alt_selected_idx,
                })
                .collect();
            return PromptRenderSnapshot {
                prompt_label: if matches!(self.kind, PromptKind::ConfirmDeleteBuffer { .. }) {
                    self.prompt_label.clone()
                } else {
                    format!("{} [Choose Action]", self.prompt_label)
                },
                input: self.input.clone(),
                cursor_pos: self.cursor_pos,
                total_candidates: self.alt_actions.len(),
                filtered_candidates: self.alt_actions.len(),
                selected_index: self.alt_selected_idx,
                scroll_offset: 0,
                max_rows: self.max_rows,
                alt_actions_active: true,
                candidates,
            };
        }

        let candidates = self
            .filtered
            .iter()
            .enumerate()
            .skip(self.scroll_offset)
            .take(visible_cap)
            .map(|(pos, (r, _))| {
                let c = self.resolve_ref(*r);
                let primary = if let Some(code) = &c.hint_code {
                    format!("[{code}] {}", c.primary)
                } else {
                    c.primary
                };
                let marked =
                    matches!(r, FilteredRef::Candidate(_)) && self.marked_ids.contains(&c.id);
                PromptCandidateSnapshot {
                    id: c.id,
                    primary,
                    secondary: c.secondary,
                    source_label: c.source_label,
                    marked,
                    selected: pos == self.selected_idx,
                }
            })
            .collect();

        PromptRenderSnapshot {
            prompt_label: self.prompt_label.clone(),
            input: self.input.clone(),
            cursor_pos: self.cursor_pos,
            total_candidates: self.candidates.len(),
            filtered_candidates: self.filtered.len(),
            selected_index: self.selected_idx,
            scroll_offset: self.scroll_offset,
            max_rows: self.max_rows,
            alt_actions_active: false,
            candidates,
        }
    }
}

fn prev_char_boundary(s: &str, pos: usize) -> usize {
    if pos == 0 {
        return 0;
    }
    let mut p = pos.min(s.len()) - 1;
    while p > 0 && !s.is_char_boundary(p) {
        p -= 1;
    }
    p
}

fn next_char_boundary(s: &str, pos: usize) -> usize {
    if pos >= s.len() {
        return s.len();
    }
    let mut p = pos + 1;
    while p < s.len() && !s.is_char_boundary(p) {
        p += 1;
    }
    p
}
