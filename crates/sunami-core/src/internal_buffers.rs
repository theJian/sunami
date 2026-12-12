use sunami_proto::{
    BufferId, HistoryNodeId, InternalBufferKind, InternalBufferRenderSnapshot,
};

use crate::buffer::WebBuffer;
use crate::command::CommandRegistry;
use crate::keymap::KeymapManager;
use crate::storage::DownloadRecord;

#[derive(Debug, Clone)]
pub enum InternalRowAction {
    FocusBuffer(BufferId),
    DeleteBuffer(BufferId),
    ToggleSuspendBuffer(BufferId),
    JumpHistoryNode(BufferId, HistoryNodeId),
    YankText(String),
    Download(String),
    None,
}

#[derive(Debug, Clone)]
pub struct InternalBufferView {
    pub lines: Vec<String>,
    pub row_actions: Vec<InternalRowAction>,
    pub delete_actions: Vec<InternalRowAction>,
    pub yank_actions: Vec<InternalRowAction>,
    pub toggle_suspend_actions: Vec<InternalRowAction>,
}

pub fn build_internal_buffer_view(
    kind: InternalBufferKind,
    buffers: &[&WebBuffer],
    focused_buffer: Option<&WebBuffer>,
    commands: &CommandRegistry,
    keymaps: &KeymapManager,
    downloads: &[DownloadRecord],
    messages: &[String],
) -> InternalBufferView {
    match kind {
        InternalBufferKind::Buffers => {
            let mut lines = vec![
                "ID    STATE       CONTEXT     MODES           URL".to_string(),
                "----  ----------  ----------  --------------  -----------------------------------".to_string(),
            ];
            let mut row_actions = vec![InternalRowAction::None, InternalRowAction::None];
            let mut delete_actions = vec![InternalRowAction::None, InternalRowAction::None];
            let mut yank_actions = vec![InternalRowAction::None, InternalRowAction::None];
            let mut toggle_suspend_actions = vec![InternalRowAction::None, InternalRowAction::None];
            for buf in buffers {
                let state = format!("{:?}", buf.lifecycle);
                let state_short = state.split('{').next().unwrap_or("Unknown").trim();
                let ctx = buf.context.badge();
                let modes = if buf.modes.is_empty() {
                    "-".to_string()
                } else {
                    buf.modes.join(",")
                };
                lines.push(format!(
                    "{:<4}  {:<10}  {:<10}  {:<14}  {}  ({})",
                    buf.id.0, state_short, ctx, modes, buf.title, buf.url
                ));
                row_actions.push(InternalRowAction::FocusBuffer(buf.id));
                delete_actions.push(InternalRowAction::DeleteBuffer(buf.id));
                yank_actions.push(InternalRowAction::YankText(buf.url.clone()));
                toggle_suspend_actions.push(InternalRowAction::ToggleSuspendBuffer(buf.id));
            }
            InternalBufferView {
                lines,
                row_actions,
                delete_actions,
                yank_actions,
                toggle_suspend_actions,
            }
        }
        InternalBufferKind::HistoryTree => {
            let mut lines = Vec::new();
            let mut row_actions = Vec::new();
            let mut delete_actions = Vec::new();
            let mut yank_actions = Vec::new();
            if let Some(buf) = focused_buffer {
                lines.push(format!("History Tree for Buffer #{} ({})", buf.id.0, buf.url));
                lines.push("Enter: jump to history node  |  ● current node".to_string());
                lines.push(String::new());
                row_actions.extend([
                    InternalRowAction::None,
                    InternalRowAction::None,
                    InternalRowAction::None,
                ]);
                delete_actions.extend([
                    InternalRowAction::None,
                    InternalRowAction::None,
                    InternalRowAction::None,
                ]);
                yank_actions.extend([
                    InternalRowAction::None,
                    InternalRowAction::None,
                    InternalRowAction::None,
                ]);
                for (node_id, text) in buf.history.render_tree_lines() {
                    lines.push(text);
                    row_actions.push(InternalRowAction::JumpHistoryNode(buf.id, node_id));
                    delete_actions.push(InternalRowAction::None);
                    let yank = buf
                        .history
                        .get(node_id)
                        .map_or(InternalRowAction::None, |n| {
                            InternalRowAction::YankText(n.url.clone())
                        });
                    yank_actions.push(yank);
                }
            } else {
                lines.push("No WebBuffer focused.".to_string());
                row_actions.push(InternalRowAction::None);
                delete_actions.push(InternalRowAction::None);
                yank_actions.push(InternalRowAction::None);
            }
            let toggle_suspend_actions = vec![InternalRowAction::None; lines.len()];
            InternalBufferView {
                lines,
                row_actions,
                delete_actions,
                yank_actions,
                toggle_suspend_actions,
            }
        }
        InternalBufferKind::Help => {
            let mut lines = vec![
                "Sunami Help — Keyboard-Driven Terminal Browser".to_string(),
                "----------------------------------------------".to_string(),
                "Prompt Buffer: Tab (mark), M-a/M-u (mark/unmark all), M-o (alt actions), Esc (cancel)".to_string(),
                "Split Panes:   C-w v (vertical), C-w s (horizontal), C-w h/j/k/l (move), C-w q (close)".to_string(),
                "Passthrough:   C-z enter, C-S-Esc or M-Esc exit".to_string(),
                String::new(),
                "Registered Commands:".to_string(),
            ];
            let mut row_actions = vec![InternalRowAction::None; lines.len()];
            for spec in commands.all() {
                lines.push(format!("  {:<28} {}", spec.name, spec.doc));
                row_actions.push(InternalRowAction::YankText(spec.name.to_string()));
            }
            let delete_actions = vec![InternalRowAction::None; lines.len()];
            let yank_actions = row_actions.clone();
            let toggle_suspend_actions = vec![InternalRowAction::None; lines.len()];
            InternalBufferView {
                lines,
                row_actions,
                delete_actions,
                yank_actions,
                toggle_suspend_actions,
            }
        }
        InternalBufferKind::Bindings => {
            let mut lines = vec![
                "KEY SEQUENCE         COMMAND                       SCOPE".to_string(),
                "-------------------  ----------------------------  ---------------".to_string(),
            ];
            let mut row_actions = vec![InternalRowAction::None, InternalRowAction::None];
            for (keys, cmd, scope) in keymaps.describe_rows() {
                lines.push(format!("{keys:<19}  {cmd:<28}  {scope}"));
                row_actions.push(InternalRowAction::YankText(cmd));
            }
            let delete_actions = vec![InternalRowAction::None; lines.len()];
            let yank_actions = row_actions.clone();
            let toggle_suspend_actions = vec![InternalRowAction::None; lines.len()];
            InternalBufferView {
                lines,
                row_actions,
                delete_actions,
                yank_actions,
                toggle_suspend_actions,
            }
        }
        InternalBufferKind::Downloads => {
            let mut lines = vec![
                "STATE         PROGRESS            FILE                           URL".to_string(),
                "------------  ------------------  -----------------------------  -------------------------".to_string(),
            ];
            let mut row_actions = vec![InternalRowAction::None, InternalRowAction::None];
            let mut yank_actions = vec![InternalRowAction::None, InternalRowAction::None];
            if downloads.is_empty() {
                lines.push("No downloads recorded.".to_string());
                row_actions.push(InternalRowAction::None);
                yank_actions.push(InternalRowAction::None);
            } else {
                for d in downloads {
                    let pct = d
                        .total_bytes
                        .filter(|t| *t > 0)
                        .map(|t| format!("{:>3}%", (d.received_bytes * 100 / t).min(100)))
                        .unwrap_or_else(|| format!("{} B", d.received_bytes));
                    let file_name = std::path::Path::new(&d.save_path)
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or(&d.save_path);
                    lines.push(format!(
                        "{:<12?}  {:<18}  {:<29}  {}",
                        d.state, pct, file_name, d.url
                    ));
                    row_actions.push(InternalRowAction::Download(d.id.clone()));
                    yank_actions.push(InternalRowAction::YankText(d.save_path.clone()));
                }
            }
            let delete_actions = vec![InternalRowAction::None; lines.len()];
            let toggle_suspend_actions = vec![InternalRowAction::None; lines.len()];
            InternalBufferView {
                lines,
                row_actions,
                delete_actions,
                yank_actions,
                toggle_suspend_actions,
            }
        }
        InternalBufferKind::Messages => {
            let mut lines = vec!["Sunami Messages Log:".to_string(), String::new()];
            let mut row_actions = vec![InternalRowAction::None, InternalRowAction::None];
            if messages.is_empty() {
                lines.push("(no messages)".to_string());
                row_actions.push(InternalRowAction::None);
            } else {
                for m in messages.iter().rev() {
                    lines.push(m.clone());
                    row_actions.push(InternalRowAction::YankText(m.clone()));
                }
            }
            let delete_actions = vec![InternalRowAction::None; lines.len()];
            let yank_actions = row_actions.clone();
            let toggle_suspend_actions = vec![InternalRowAction::None; lines.len()];
            InternalBufferView {
                lines,
                row_actions,
                delete_actions,
                yank_actions,
                toggle_suspend_actions,
            }
        }
    }
}

pub fn render_snapshot(
    kind: InternalBufferKind,
    view: &InternalBufferView,
    scroll_offset: usize,
    selected_line: usize,
) -> InternalBufferRenderSnapshot {
    InternalBufferRenderSnapshot {
        kind,
        title: kind.title().to_string(),
        scroll_offset,
        selected_line,
        lines: view.lines.clone(),
    }
}
