# Using DevTools in Sunami

Focus a page and press `F12` or, in Normal mode, `g D`. The equivalent command is `toggle-devtools`. DevTools opens below that page and takes 40% of the available rows. Other panes keep their positions.

Click Console to type JavaScript. With automatic Insert mode enabled, press `Esc` to return to Normal mode before entering commands. From either the page or its inspector, use `:devtools-dock-right` or `:devtools-dock-bottom`. The active panel stays selected. Drag the top or left edge of DevTools where it meets the page with the primary mouse button to give DevTools 15–85% of the available width or height.

Each time DevTools opens, Sunami requests the terminal background color and selects a light or dark inspector theme. It falls back to system appearance when the terminal gives no usable reply within 250 ms. The inspected page keeps its own color preference.

Press `F12` again to close DevTools and return to the inspected page. Each window can have one inspector. If another window is already inspecting that page, close its inspector first. DevTools follows navigation within the same runtime and closes when the runtime goes away.

Sunami saves the side and one size fraction shared by both orientations in `devtools.json` under the data directory. Restarting restores ordinary pages. The next toggle uses the saved layout, or the defaults if the file is missing or invalid.

## How attachment works

The daemon pairs a transient inspector buffer with a page by buffer ID and runtime generation. The engine creates a hidden sandboxed offscreen window, assigns its contents with `setDevToolsWebContents`, then calls `openDevTools` in detached mode. The daemon adds the split after attachment succeeds. Redocking changes only the split axis. Closing either runtime releases the attachment.

The inspector shares the frame and input transport with pages. It skips the page preload, document policies and user styles. The browser-level loopback CDP bridge continues handling dialogs and file selection independently. Target discovery remains available to other callers.
