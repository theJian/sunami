const { app } = require("electron");

// A native dialog can reveal a hidden parent even when the CDP reply succeeds.
app.on("browser-window-created", (_event, win) => {
  const report = () => console.log(JSON.stringify({ type: "window_shown", id: win.id }));
  if (win.isVisible()) report();
  win.on("show", report);
});

require("../dist/main.js");

app.commandLine.removeSwitch("remote-allow-origins");
