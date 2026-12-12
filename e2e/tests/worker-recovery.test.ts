import { describe, expect, test } from "bun:test";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import type { DaemonStatusResult } from "../src/daemon-ipc";
import { withSunamiSession } from "../src/sunami";

function writeExecWrapper(targetPath: string, scriptPath: string): void {
  const execQuoted = process.execPath.replace(/'/g, "'\\''");
  const scriptQuoted = scriptPath.replace(/'/g, "'\\''");
  fs.writeFileSync(targetPath, `#!/bin/sh\nexec '${execQuoted}' '${scriptQuoted}' "$@"\n`);
  fs.chmodSync(targetPath, 0o755);
}

async function runWorkerRecoveryTest(crash: boolean): Promise<void> {
  const fakeEngineDir = fs.mkdtempSync(path.join(os.tmpdir(), "sunami-fake-engine-"));
  try {
    const fakeElectron = path.resolve(import.meta.dir, "../src/fake-electron.ts");
    const electronBin = path.join(fakeEngineDir, "node_modules/.bin/electron");
    fs.mkdirSync(path.dirname(electronBin), { recursive: true });
    writeExecWrapper(electronBin, fakeElectron);
    fs.mkdirSync(path.join(fakeEngineDir, "dist"), { recursive: true });
    fs.writeFileSync(path.join(fakeEngineDir, "dist/main.js"), "");

    const modePath = path.join(fakeEngineDir, "mode");
    const startsPath = path.join(fakeEngineDir, "starts");
    fs.writeFileSync(modePath, "healthy");

    await withSunamiSession(
      crash ? "worker-recovery-crash" : "worker-recovery-missing",
      async (session) => {
        const ipc = await session.connectIpc();
        try {
          const initial = await ipc.request<DaemonStatusResult>("daemon_status");
          expect(initial.engine_pid).toBeGreaterThan(1);

          if (crash) {
            fs.writeFileSync(modePath, "crash");
          } else {
            fs.unlinkSync(electronBin);
          }
          process.kill(initial.engine_pid, "SIGTERM");

          let state: DaemonStatusResult | null = null;
          const deadline = Date.now() + 8000;
          while (Date.now() < deadline) {
            const start = performance.now();
            state = await ipc.request<DaemonStatusResult>("daemon_status");
            const elapsed = performance.now() - start;
            expect(elapsed, "status blocked during backoff").toBeLessThan(450);
            if (state.recovery_paused) break;
            await Bun.sleep(40);
          }
          expect(state?.recovery_paused, "retry budget must end in a visible pause").toBe(true);

          const startCount = fs
            .readFileSync(startsPath, "utf8")
            .split("\n")
            .filter(Boolean).length;
          expect(startCount).toBe(crash ? 4 : 1);

          fs.writeFileSync(modePath, "slow");
          if (!crash) {
            writeExecWrapper(electronBin, fakeElectron);
          }

          const reload = await ipc.request<{ ok: boolean }>("run_command", {
            command: "reload-engine",
            args: [],
            buffer_id: null,
          });
          expect(reload.ok).toBe(true);

          await Bun.sleep(300);
          const pingStart = performance.now();
          await ipc.request<DaemonStatusResult>("daemon_status");
          expect(performance.now() - pingStart, "status blocked during startup").toBeLessThan(450);

          let alive = false;
          const aliveDeadline = Date.now() + 5000;
          while (Date.now() < aliveDeadline) {
            const st = await ipc.request<DaemonStatusResult>("daemon_status");
            if (st.engine_alive) {
              alive = true;
              break;
            }
            await Bun.sleep(30);
          }
          expect(alive).toBe(true);

          await ipc.request("daemon_stop");
          expect(await session.waitForDaemonExit(6000)).toBe(0);
        } finally {
          ipc.close();
        }
      },
      { engineDir: fakeEngineDir },
    );
  } finally {
    fs.rmSync(fakeEngineDir, { recursive: true, force: true });
  }
}

describe("sunami worker recovery E2E", () => {
  test(
    "recovery pauses after repeated worker crashes and resumes via reload-engine",
    async () => {
      await runWorkerRecoveryTest(true);
    },
    30_000,
  );

  test(
    "recovery pauses when electron binary is missing and resumes via reload-engine",
    async () => {
      await runWorkerRecoveryTest(false);
    },
    30_000,
  );
});
