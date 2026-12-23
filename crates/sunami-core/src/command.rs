use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandScope {
    Global,
    WebBuffer,
}

#[derive(Debug, Clone)]
pub struct CommandSpec {
    pub name: &'static str,
    pub doc: &'static str,
    pub scope: CommandScope,
    pub args_hint: &'static str,
}

/// Central registry exposing every command once to keymaps, Prompt Buffer, `*Help*`, and `sunami cmd`.
#[derive(Debug, Clone)]
pub struct CommandRegistry {
    commands: BTreeMap<&'static str, CommandSpec>,
}

impl Default for CommandRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl CommandRegistry {
    pub fn new() -> Self {
        let specs = [
            CommandSpec { name: "scroll-down", doc: "Scroll focused web buffer down.", scope: CommandScope::WebBuffer, args_hint: "" },
            CommandSpec { name: "scroll-up", doc: "Scroll focused web buffer up.", scope: CommandScope::WebBuffer, args_hint: "" },
            CommandSpec { name: "scroll-left", doc: "Scroll focused web buffer left.", scope: CommandScope::WebBuffer, args_hint: "" },
            CommandSpec { name: "scroll-right", doc: "Scroll focused web buffer right.", scope: CommandScope::WebBuffer, args_hint: "" },
            CommandSpec { name: "scroll-page-down", doc: "Scroll down half a page.", scope: CommandScope::WebBuffer, args_hint: "" },
            CommandSpec { name: "scroll-page-up", doc: "Scroll up half a page.", scope: CommandScope::WebBuffer, args_hint: "" },
            CommandSpec { name: "scroll-to-top", doc: "Scroll to top of page.", scope: CommandScope::WebBuffer, args_hint: "" },
            CommandSpec { name: "scroll-to-bottom", doc: "Scroll to bottom of page.", scope: CommandScope::WebBuffer, args_hint: "" },
            CommandSpec { name: "history-backwards", doc: "Move back in branching history tree.", scope: CommandScope::WebBuffer, args_hint: "" },
            CommandSpec { name: "history-forwards", doc: "Move forward along last-active history branch.", scope: CommandScope::WebBuffer, args_hint: "" },
            CommandSpec { name: "history-forwards-all-query", doc: "Query all descendant history branches.", scope: CommandScope::WebBuffer, args_hint: "" },
            CommandSpec { name: "history-all-query", doc: "Query all history nodes of current buffer.", scope: CommandScope::WebBuffer, args_hint: "" },
            CommandSpec { name: "history-tree", doc: "Open *History-Tree* internal buffer.", scope: CommandScope::Global, args_hint: "" },
            CommandSpec { name: "reload-current-buffer", doc: "Reload focused web buffer.", scope: CommandScope::WebBuffer, args_hint: "" },
            CommandSpec { name: "reload-no-cache", doc: "Reload focused web buffer bypassing cache.", scope: CommandScope::WebBuffer, args_hint: "" },
            CommandSpec { name: "set-url", doc: "Navigate current buffer via Prompt Buffer (or direct URL arg).", scope: CommandScope::Global, args_hint: "[url]" },
            CommandSpec { name: "set-url-new-buffer", doc: "Open URL in a new buffer.", scope: CommandScope::Global, args_hint: "[url]" },
            CommandSpec { name: "set-url-prefill", doc: "Edit current URL in Prompt Buffer.", scope: CommandScope::WebBuffer, args_hint: "" },
            CommandSpec { name: "follow-hint", doc: "Start Nyxt hybrid link hinting in current buffer.", scope: CommandScope::WebBuffer, args_hint: "" },
            CommandSpec { name: "follow-hint-new-buffer", doc: "Start hybrid link hinting opening targets in new background buffers.", scope: CommandScope::WebBuffer, args_hint: "" },
            CommandSpec { name: "copy-hint-url", doc: "Copy URL of selected link hint.", scope: CommandScope::WebBuffer, args_hint: "" },
            CommandSpec { name: "copy-selection", doc: "Copy selected text in current buffer to clipboard.", scope: CommandScope::WebBuffer, args_hint: "" },
            CommandSpec { name: "copy-url", doc: "Copy current buffer URL to clipboard.", scope: CommandScope::WebBuffer, args_hint: "" },
            CommandSpec { name: "copy-title", doc: "Copy current buffer title to clipboard.", scope: CommandScope::WebBuffer, args_hint: "" },
            CommandSpec { name: "paste-url", doc: "Open clipboard URL in current buffer.", scope: CommandScope::Global, args_hint: "" },
            CommandSpec { name: "paste-url-new-buffer", doc: "Open clipboard URL in new buffer.", scope: CommandScope::Global, args_hint: "" },
            CommandSpec { name: "find-in-page", doc: "Search text inside current web buffer.", scope: CommandScope::WebBuffer, args_hint: "[query]" },
            CommandSpec { name: "find-prev", doc: "Search backwards inside current web buffer.", scope: CommandScope::WebBuffer, args_hint: "[query]" },
            CommandSpec { name: "next-match", doc: "Jump to next find-in-page match.", scope: CommandScope::WebBuffer, args_hint: "" },
            CommandSpec { name: "prev-match", doc: "Jump to previous find-in-page match.", scope: CommandScope::WebBuffer, args_hint: "" },
            CommandSpec { name: "jump-to-heading", doc: "Fuzzy-jump to heading in current page.", scope: CommandScope::WebBuffer, args_hint: "" },
            CommandSpec { name: "switch-buffer", doc: "Switch focused pane to another buffer.", scope: CommandScope::Global, args_hint: "" },
            CommandSpec { name: "list-buffers", doc: "Open *Buffers* management view.", scope: CommandScope::Global, args_hint: "" },
            CommandSpec { name: "delete-current-buffer", doc: "Close the currently focused buffer.", scope: CommandScope::Global, args_hint: "" },
            CommandSpec { name: "reopen-last-buffer", doc: "Reopen the most recently closed buffer.", scope: CommandScope::Global, args_hint: "" },
            CommandSpec { name: "previous-buffer", doc: "Switch to previous buffer.", scope: CommandScope::Global, args_hint: "" },
            CommandSpec { name: "next-buffer", doc: "Switch to next buffer.", scope: CommandScope::Global, args_hint: "" },
            CommandSpec { name: "new-private-buffer", doc: "Open a new ephemeral private buffer.", scope: CommandScope::Global, args_hint: "[url]" },
            CommandSpec { name: "set-bookmark", doc: "Save current URL as a bookmark.", scope: CommandScope::WebBuffer, args_hint: "" },
            CommandSpec { name: "open-bookmark", doc: "Open a bookmark via Prompt Buffer.", scope: CommandScope::Global, args_hint: "" },
            CommandSpec { name: "delete-bookmark", doc: "Delete bookmark(s) via Prompt Buffer.", scope: CommandScope::Global, args_hint: "" },
            CommandSpec { name: "vi-normal-mode", doc: "Return pane to Vi Normal mode.", scope: CommandScope::Global, args_hint: "" },
            CommandSpec { name: "vi-insert-mode", doc: "Enter Vi Insert mode forwarding keys to page.", scope: CommandScope::WebBuffer, args_hint: "" },
            CommandSpec { name: "passthrough-mode", doc: "Enter Passthrough mode (exit with C-S-Esc or M-Esc).", scope: CommandScope::WebBuffer, args_hint: "" },
            CommandSpec { name: "execute-command", doc: "Open Prompt Buffer to invoke any named command.", scope: CommandScope::Global, args_hint: "" },
            CommandSpec { name: "zoom-in", doc: "Increase page zoom by 10%.", scope: CommandScope::WebBuffer, args_hint: "" },
            CommandSpec { name: "zoom-out", doc: "Decrease page zoom by 10%.", scope: CommandScope::WebBuffer, args_hint: "" },
            CommandSpec { name: "zoom-reset", doc: "Reset page zoom to 100%.", scope: CommandScope::WebBuffer, args_hint: "" },
            CommandSpec { name: "toggle-mouse-mode", doc: "Toggle mouse capture in this window (Alt+M).", scope: CommandScope::Global, args_hint: "" },
            CommandSpec { name: "toggle-devtools", doc: "Open Chromium DevTools inside a split pane.", scope: CommandScope::WebBuffer, args_hint: "" },
            CommandSpec { name: "devtools-dock-bottom", doc: "Dock DevTools below the inspected page.", scope: CommandScope::WebBuffer, args_hint: "" },
            CommandSpec { name: "devtools-dock-right", doc: "Dock DevTools to the right of the inspected page.", scope: CommandScope::WebBuffer, args_hint: "" },
            CommandSpec { name: "split-vertical", doc: "Split focused pane side-by-side (left | right).", scope: CommandScope::Global, args_hint: "" },
            CommandSpec { name: "split-horizontal", doc: "Split focused pane top / bottom.", scope: CommandScope::Global, args_hint: "" },
            CommandSpec { name: "focus-pane-left", doc: "Focus pane to the left.", scope: CommandScope::Global, args_hint: "" },
            CommandSpec { name: "focus-pane-down", doc: "Focus pane below.", scope: CommandScope::Global, args_hint: "" },
            CommandSpec { name: "focus-pane-up", doc: "Focus pane above.", scope: CommandScope::Global, args_hint: "" },
            CommandSpec { name: "focus-pane-right", doc: "Focus pane to the right.", scope: CommandScope::Global, args_hint: "" },
            CommandSpec { name: "focus-next-pane", doc: "Cycle focus to the next split pane.", scope: CommandScope::Global, args_hint: "" },
            CommandSpec { name: "close-pane", doc: "Close the focused split pane.", scope: CommandScope::Global, args_hint: "" },
            CommandSpec { name: "close-other-panes", doc: "Close all panes except the focused pane.", scope: CommandScope::Global, args_hint: "" },
            CommandSpec { name: "balance-panes", doc: "Equalize split pane ratios.", scope: CommandScope::Global, args_hint: "" },
            CommandSpec { name: "toggle-mode", doc: "Toggle a named mode on focused buffer.", scope: CommandScope::WebBuffer, args_hint: "<mode-name>" },
            CommandSpec { name: "toggle-blocker-mode", doc: "Toggle blocker-mode.", scope: CommandScope::Global, args_hint: "" },
            CommandSpec { name: "toggle-dark-mode", doc: "Toggle dark-mode on current buffer.", scope: CommandScope::WebBuffer, args_hint: "" },
            CommandSpec { name: "toggle-no-script-mode", doc: "Toggle no-script-mode on current buffer.", scope: CommandScope::WebBuffer, args_hint: "" },
            CommandSpec { name: "toggle-reader-mode", doc: "Toggle reader-mode article view on current buffer.", scope: CommandScope::WebBuffer, args_hint: "" },
            CommandSpec { name: "reload-engine", doc: "Resume paused browser engine recovery.", scope: CommandScope::Global, args_hint: "" },
            CommandSpec { name: "reload-config", doc: "Reload config.toml, keymaps, UserScripts, and UserStyles.", scope: CommandScope::Global, args_hint: "" },
            CommandSpec { name: "update-blocklists", doc: "Update content blocker filter lists.", scope: CommandScope::Global, args_hint: "" },
            CommandSpec { name: "reconnect-ssh", doc: "Reconnect dropped SSH SOCKS5 tunnel.", scope: CommandScope::Global, args_hint: "" },
            CommandSpec { name: "describe-bindings", doc: "Open *Bindings* internal buffer.", scope: CommandScope::Global, args_hint: "" },
            CommandSpec { name: "describe-command", doc: "Inspect command documentation in *Help*.", scope: CommandScope::Global, args_hint: "[command]" },
            CommandSpec { name: "list-downloads", doc: "Open *Downloads* internal buffer.", scope: CommandScope::Global, args_hint: "" },
            CommandSpec { name: "messages", doc: "Open *Messages* internal buffer.", scope: CommandScope::Global, args_hint: "" },
            CommandSpec { name: "help", doc: "Open *Help* internal buffer.", scope: CommandScope::Global, args_hint: "" },
            CommandSpec { name: "quit-client", doc: "Detach current terminal window without closing sunamid.", scope: CommandScope::Global, args_hint: "" },
            CommandSpec { name: "quit", doc: "Save session and shut down sunamid cleanly.", scope: CommandScope::Global, args_hint: "" },
        ];

        let mut commands = BTreeMap::new();
        for spec in specs {
            commands.insert(spec.name, spec);
        }
        Self { commands }
    }

    pub fn get(&self, name: &str) -> Option<&CommandSpec> {
        self.commands.get(name)
    }

    pub fn all(&self) -> impl Iterator<Item = &CommandSpec> {
        self.commands.values()
    }
}
