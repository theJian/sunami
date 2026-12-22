import * as net from "node:net";
import { app, screen } from "electron";

import { emitEvent, startRequestLoop } from "./protocol";
import { RuntimeManager } from "./runtime-manager";

app.commandLine.appendSwitch("disable-renderer-backgrounding");
app.commandLine.appendSwitch("disable-background-timer-throttling");
app.commandLine.appendSwitch("disable-backgrounding-occluded-windows");
// The in-pane inspector connects to the loopback CDP server from this origin.
app.commandLine.appendSwitch("remote-allow-origins", "devtools://devtools");

function allocateLoopbackPort(): Promise<number> {
  return new Promise((resolve, reject) => {
    const srv = net.createServer();
    srv.unref();
    srv.on("error", reject);
    srv.listen(0, "127.0.0.1", () => {
      const addr = srv.address();
      if (!addr || typeof addr === "string") {
        srv.close();
        reject(new Error("failed to allocate loopback port"));
        return;
      }
      const port = addr.port;
      srv.close(() => resolve(port));
    });
  });
}

function readArgDebugPort(): number | null {
  const arg = process.argv.find((a) => a.startsWith("--remote-debugging-port="));
  if (!arg) return null;
  const n = Number(arg.split("=")[1]);
  return Number.isInteger(n) && n > 0 ? n : null;
}

async function bootstrap(): Promise<void> {
  const prePort = readArgDebugPort();
  const debugPort = prePort ?? (await allocateLoopbackPort());
  if (!prePort) {
    app.commandLine.appendSwitch("remote-debugging-port", String(debugPort));
    app.commandLine.appendSwitch("remote-debugging-address", "127.0.0.1");
  }

  if (process.platform === "darwin" && app.dock) {
    app.dock.hide();
  }

  // Keep headless Electron alive even when zero visible native windows are shown.
  app.on("window-all-closed", () => {});

  await app.whenReady();

  let displayScale = 1;
  try {
    displayScale =
      screen.getDisplayNearestPoint(screen.getCursorScreenPoint()).scaleFactor ||
      screen.getPrimaryDisplay().scaleFactor ||
      1;
  } catch {
    displayScale = 1;
  }

  const manager = new RuntimeManager(debugPort);
  let shuttingDown = false;
  startRequestLoop(
    (req) => {
      if (req.type === "shutdown") {
        shuttingDown = true;
      }
      return manager.handleRequest(req);
    },
    () => {
      if (shuttingDown) return;
      shuttingDown = true;
      void manager.handleRequest({ type: "shutdown" });
    }
  );

  const gpuOsr = !process.argv.includes("--disable-gpu-osr");
  emitEvent({
    type: "engine_ready",
    pid: process.pid,
    debug_port: debugPort,
    gpu_osr: gpuOsr,
    display_scale: displayScale,
  });
}

void bootstrap().catch((err) => {
  process.stderr.write(`[sunami-engine] fatal startup error: ${String(err)}\n`);
  process.exit(1);
});
