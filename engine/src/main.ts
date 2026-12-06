import * as net from "node:net";
import { app } from "electron";

import { emitEvent, startRequestLoop } from "./protocol";
import { RuntimeManager } from "./runtime-manager";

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

  const manager = new RuntimeManager(debugPort);
  startRequestLoop((req) => manager.handleRequest(req));

  const gpuOsr = !process.argv.includes("--disable-gpu-osr");
  emitEvent({
    type: "engine_ready",
    pid: process.pid,
    debug_port: debugPort,
    gpu_osr: gpuOsr,
  });
}

void bootstrap().catch((err) => {
  process.stderr.write(`[sunami-engine] fatal startup error: ${String(err)}\n`);
  process.exit(1);
});
