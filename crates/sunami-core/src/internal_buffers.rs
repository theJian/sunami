use sunami_proto::{BufferId, HistoryNodeId, InternalBufferKind, InternalBufferRenderSnapshot};

use crate::buffer::WebBuffer;
use crate::command::CommandRegistry;
use crate::keymap::KeymapManager;
use crate::storage::DownloadRecord;

#[derive(Debug, Clone)]
pub enum InternalTarget {
    Buffer(BufferId),
    HistoryNode(BufferId, HistoryNodeId),
    Download(String),
    YankText(String),
    None,
}

#[derive(Debug, Clone)]
pub struct InternalRow {
    pub text: String,
    pub target: InternalTarget,
}

fn plain(text: impl Into<String>) -> InternalRow {
    InternalRow {
        text: text.into(),
        target: InternalTarget::None,
    }
}

pub fn build_internal_buffer_view(
    kind: InternalBufferKind,
    buffers: &[&WebBuffer],
    focused_buffer: Option<&WebBuffer>,
    commands: &CommandRegistry,
    keymaps: &KeymapManager,
    downloads: &[DownloadRecord],
    messages: &[String],
) -> Vec<InternalRow> {
    let mut rows = Vec::new();
    match kind {
        InternalBufferKind::Buffers => {
            rows.extend([
                plain("ID    STATE       CONTEXT     MODES           URL"),
                plain("----  ----------  ----------  --------------  -----------------------------------"),
            ]);
            for buf in buffers {
                let state = format!("{:?}", buf.lifecycle);
                let state_short = state.split('{').next().unwrap_or("Unknown").trim();
                let ctx = buf.context.badge();
                let modes = if buf.modes.is_empty() {
                    "-".to_string()
                } else {
                    buf.modes.join(",")
                };
                rows.push(InternalRow {
                    text: format!(
                        "{:<4}  {:<10}  {:<10}  {:<14}  {}  ({})",
                        buf.id.0, state_short, ctx, modes, buf.title, buf.url
                    ),
                    target: InternalTarget::Buffer(buf.id),
                });
            }
        }
        InternalBufferKind::HistoryTree => {
            let Some(buf) = focused_buffer else {
                return vec![plain("No WebBuffer focused.")];
            };
            rows.extend([
                plain(format!(
                    "History Tree for Buffer #{} ({})",
                    buf.id.0, buf.url
                )),
                plain("Enter: jump to history node  |  ● current node"),
                plain(""),
            ]);
            for (node_id, text) in buf.history.render_tree_lines() {
                rows.push(InternalRow {
                    text,
                    target: InternalTarget::HistoryNode(buf.id, node_id),
                });
            }
        }
        InternalBufferKind::Help => {
            rows.extend([
                plain("Sunami Help — Keyboard-Driven Terminal Browser"),
                plain("----------------------------------------------"),
                plain("Prompt Buffer: Tab (mark), M-a/M-u (mark/unmark all), M-o (alt actions), Esc (cancel)"),
                plain("Split Panes:   C-w v (vertical), C-w s (horizontal), C-w h/j/k/l (move), C-w q (close)"),
                plain("Passthrough:   C-z enter, C-S-Esc or M-Esc exit"),
                plain(""),
                plain("Registered Commands:"),
            ]);
            for spec in commands.all() {
                rows.push(InternalRow {
                    text: format!("  {:<28} {}", spec.name, spec.doc),
                    target: InternalTarget::YankText(spec.name.to_string()),
                });
            }
        }
        InternalBufferKind::Bindings => {
            rows.extend([
                plain("KEY SEQUENCE         COMMAND                       SCOPE"),
                plain("-------------------  ----------------------------  ---------------"),
            ]);
            for (keys, cmd, scope) in keymaps.describe_rows() {
                rows.push(InternalRow {
                    text: format!("{keys:<19}  {cmd:<28}  {scope}"),
                    target: InternalTarget::YankText(cmd),
                });
            }
        }
        InternalBufferKind::Downloads => {
            rows.extend([
                plain("STATE         PROGRESS            FILE                           URL"),
                plain("------------  ------------------  -----------------------------  -------------------------"),
            ]);
            if downloads.is_empty() {
                rows.push(plain("No downloads recorded."));
            }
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
                rows.push(InternalRow {
                    text: format!(
                        "{:<12?}  {:<18}  {:<29}  {}",
                        d.state, pct, file_name, d.url
                    ),
                    target: InternalTarget::Download(d.id.clone()),
                });
            }
        }
        InternalBufferKind::Messages => {
            rows.extend([plain("Sunami Messages Log:"), plain("")]);
            if messages.is_empty() {
                rows.push(plain("(no messages)"));
            }
            for message in messages.iter().rev() {
                rows.push(InternalRow {
                    text: message.clone(),
                    target: InternalTarget::YankText(message.clone()),
                });
            }
        }
    }
    rows
}

pub fn render_snapshot(
    kind: InternalBufferKind,
    rows: Vec<InternalRow>,
    scroll_offset: usize,
    selected_line: usize,
) -> InternalBufferRenderSnapshot {
    InternalBufferRenderSnapshot {
        kind,
        title: kind.title().to_string(),
        scroll_offset,
        selected_line,
        lines: rows.into_iter().map(|row| row.text).collect(),
    }
}
