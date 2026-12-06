use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use sunami_proto::HistoryNodeId;

/// Single node inside a buffer's branching navigation history tree.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HistoryNode {
    pub id: HistoryNodeId,
    pub parent: Option<HistoryNodeId>,
    pub children: Vec<HistoryNodeId>,
    pub url: String,
    pub title: String,
    pub visited_at: i64,
    pub scroll_pos: (f64, f64),
}

/// Append-only branching tree preserving forward history branches after back-navigation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HistoryTree {
    nodes: HashMap<HistoryNodeId, HistoryNode>,
    root: HistoryNodeId,
    current: HistoryNodeId,
    next_id: u64,
    last_active_child: HashMap<HistoryNodeId, HistoryNodeId>,
}

impl HistoryTree {
    pub fn new(url: impl Into<String>, title: impl Into<String>, visited_at: i64) -> Self {
        let root_id = HistoryNodeId(1);
        let root = HistoryNode {
            id: root_id,
            parent: None,
            children: Vec::new(),
            url: url.into(),
            title: title.into(),
            visited_at,
            scroll_pos: (0.0, 0.0),
        };
        let mut nodes = HashMap::new();
        nodes.insert(root_id, root);
        Self {
            nodes,
            root: root_id,
            current: root_id,
            next_id: 2,
            last_active_child: HashMap::new(),
        }
    }

    pub fn current_id(&self) -> HistoryNodeId {
        self.current
    }

    pub fn root_id(&self) -> HistoryNodeId {
        self.root
    }

    pub fn current(&self) -> &HistoryNode {
        &self.nodes[&self.current]
    }

    pub fn get(&self, id: HistoryNodeId) -> Option<&HistoryNode> {
        self.nodes.get(&id)
    }

    pub fn update_current_title(&mut self, title: impl Into<String>) {
        if let Some(node) = self.nodes.get_mut(&self.current) {
            node.title = title.into();
        }
    }

    /// Visits `url` from `current`. Reuses the current node if `url` is identical;
    /// otherwise appends a new child node (branching when `current` already has children).
    pub fn visit(
        &mut self,
        url: impl Into<String>,
        title: impl Into<String>,
        visited_at: i64,
    ) -> HistoryNodeId {
        let url = url.into();
        let title = title.into();
        if self.nodes[&self.current].url == url {
            let node = self.nodes.get_mut(&self.current).unwrap();
            if !title.is_empty() {
                node.title = title;
            }
            node.visited_at = visited_at;
            return self.current;
        }

        let id = HistoryNodeId(self.next_id);
        self.next_id += 1;
        let parent_id = self.current;

        let node = HistoryNode {
            id,
            parent: Some(parent_id),
            children: Vec::new(),
            url,
            title,
            visited_at,
            scroll_pos: (0.0, 0.0),
        };
        self.nodes.insert(id, node);
        if let Some(parent) = self.nodes.get_mut(&parent_id) {
            parent.children.push(id);
        }
        self.last_active_child.insert(parent_id, id);
        self.current = id;
        id
    }

    /// Moves to the parent node, preserving the current branch as `last_active_child`.
    pub fn back(&mut self) -> Option<&HistoryNode> {
        let parent_id = self.nodes.get(&self.current)?.parent?;
        self.last_active_child.insert(parent_id, self.current);
        self.current = parent_id;
        self.nodes.get(&parent_id)
    }

    /// Moves forward along the most recently active child branch (or last child).
    pub fn forward(&mut self) -> Option<&HistoryNode> {
        let cur = self.nodes.get(&self.current)?;
        if cur.children.is_empty() {
            return None;
        }
        let target = self
            .last_active_child
            .get(&self.current)
            .copied()
            .filter(|id| cur.children.contains(id))
            .unwrap_or_else(|| *cur.children.last().unwrap());
        self.current = target;
        self.nodes.get(&target)
    }

    /// Lists all descendant nodes reachable from `current` for `history-forwards-all-query`.
    pub fn forward_branches(&self) -> Vec<&HistoryNode> {
        let mut out = Vec::new();
        let mut stack: Vec<HistoryNodeId> = self
            .nodes
            .get(&self.current)
            .map(|n| n.children.iter().rev().copied().collect())
            .unwrap_or_default();
        while let Some(id) = stack.pop() {
            if let Some(node) = self.nodes.get(&id) {
                out.push(node);
                for child in node.children.iter().rev() {
                    stack.push(*child);
                }
            }
        }
        out
    }

    /// Returns all nodes in insertion/ID order.
    pub fn all_nodes(&self) -> Vec<&HistoryNode> {
        let mut nodes: Vec<&HistoryNode> = self.nodes.values().collect();
        nodes.sort_by_key(|n| n.id.0);
        nodes
    }

    /// Jumps directly to `target`, updating `last_active_child` along its ancestor chain.
    pub fn jump_to(&mut self, target: HistoryNodeId) -> Option<&HistoryNode> {
        if !self.nodes.contains_key(&target) {
            return None;
        }
        let mut cursor = target;
        while let Some(parent) = self.nodes.get(&cursor).and_then(|n| n.parent) {
            self.last_active_child.insert(parent, cursor);
            cursor = parent;
        }
        self.current = target;
        self.nodes.get(&target)
    }

    /// Renders an ASCII/Unicode branching tree for `*History-Tree*`, returning `(node_id, line)`.
    pub fn render_tree_lines(&self) -> Vec<(HistoryNodeId, String)> {
        let mut lines = Vec::new();
        self.render_subtree(self.root, "", true, true, &mut lines);
        lines
    }

    fn render_subtree(
        &self,
        id: HistoryNodeId,
        prefix: &str,
        is_last: bool,
        is_root: bool,
        out: &mut Vec<(HistoryNodeId, String)>,
    ) {
        let Some(node) = self.nodes.get(&id) else {
            return;
        };
        let marker = if id == self.current { "●" } else { "○" };
        let connector = if is_root {
            ""
        } else if is_last {
            "└─ "
        } else {
            "├─ "
        };
        let label = if node.title.is_empty() {
            node.url.as_str()
        } else {
            node.title.as_str()
        };
        out.push((
            id,
            format!("{prefix}{connector}{marker} {label}  ({})", node.url),
        ));

        let next_prefix = if is_root {
            String::new()
        } else if is_last {
            format!("{prefix}   ")
        } else {
            format!("{prefix}│  ")
        };

        for (idx, child) in node.children.iter().enumerate() {
            let child_last = idx + 1 == node.children.len();
            self.render_subtree(*child, &next_prefix, child_last, false, out);
        }
    }
}
