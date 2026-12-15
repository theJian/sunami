import { describe, expect, test } from "bun:test";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { DaemonIpcClient } from "../src/daemon-ipc";
import { type DaemonStatusResult, withSunamiSession } from "../src/sunami";

function writeExecWrapper(targetPath: string, scriptPath: string): void {
  const execQuoted = process.execPath.replace(/'/g, "'\\''");
  const scriptQuoted = scriptPath.replace(/'/g, "'\\''");
  fs.writeFileSync(targetPath, `#!/bin/sh\nexec '${execQuoted}' '${scriptQuoted}' "$@"\n`);
  fs.chmodSync(targetPath, 0o755);
}

function createFakeEngine(mode: string): string {
  const fakeEngineDir = fs.mkdtempSync(path.join(os.tmpdir(), "sunami-fake-engine-"));
  const electronBin = path.join(fakeEngineDir, "node_modules/.bin/electron");
  fs.mkdirSync(path.dirname(electronBin), { recursive: true });
  writeExecWrapper(electronBin, path.resolve(import.meta.dir, "../src/fake-electron.ts"));
  fs.mkdirSync(path.join(fakeEngineDir, "dist"), { recursive: true });
  fs.writeFileSync(path.join(fakeEngineDir, "dist/main.js"), "");
  fs.writeFileSync(path.join(fakeEngineDir, "mode"), mode);
  return fakeEngineDir;
}

async function runWorkerRecoveryTest(crash: boolean): Promise<void> {
  const fakeEngineDir = createFakeEngine("healthy");
  try {
    const fakeElectron = path.resolve(import.meta.dir, "../src/fake-electron.ts");
    const electronBin = path.join(fakeEngineDir, "node_modules/.bin/electron");

    const modePath = path.join(fakeEngineDir, "mode");
    const startsPath = path.join(fakeEngineDir, "starts");

    await withSunamiSession(
      crash ? "worker-recovery-crash" : "worker-recovery-missing",
      async (session) => {
        const initial = await session.daemonStatus();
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
          state = await session.daemonStatus();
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

        const reloadRes = await session.runCli(["cmd", "reload-engine"]);
        expect(reloadRes.exitCode).toBe(0);
        const reloadJson = JSON.parse(reloadRes.stdout) as { ok: boolean };
        expect(reloadJson.ok).toBe(true);

        await Bun.sleep(300);
        const pingStart = performance.now();
        await session.daemonStatus();
        expect(performance.now() - pingStart, "status blocked during startup").toBeLessThan(450);

        let alive = false;
        const aliveDeadline = Date.now() + 5000;
        while (Date.now() < aliveDeadline) {
          const st = await session.daemonStatus();
          if (st.engine_alive) {
            alive = true;
            break;
          }
          await Bun.sleep(30);
        }
        expect(alive).toBe(true);

        const stopRes = await session.runCli(["daemon", "stop"]);
        expect(stopRes.exitCode).toBe(0);
        expect(await session.waitForDaemonExit(6000)).toBe(0);
      },
      { engineDir: fakeEngineDir },
    );
  } finally {
    fs.rmSync(fakeEngineDir, { recursive: true, force: true });
  }
}

describe("sunami worker recovery E2E", () => {
  for (const disabled of [false, true]) {
    test(`delayed hints, attachment rollback and GPU override (disabled=${disabled})`, async () => {
      const engineDir = createFakeEngine("controlled");
      const marker = (name: string) => path.join(engineDir, name);
      const waitFor = async (name: string) => {
        const deadline = Date.now() + 2000;
        while (!fs.existsSync(marker(name)) && Date.now() < deadline) await Bun.sleep(10);
        expect(fs.existsSync(marker(name)), name).toBe(true);
      };
      try {
        await withSunamiSession("delayed-hints", async (session) => {
          const first = await DaemonIpcClient.connect(session.socketPath);
          const second = await DaemonIpcClient.connect(session.socketPath);
          const attach = {
            cols: 80, rows: 25, cell_w: 10, cell_h: 20, dpr: 1, ssh_host: null,
            initial_urls: ["https://ok.test/"], context: { kind: "profile", name: "default" },
          };
          try {
            expect((await first.request("attach_window", attach)).type).toBe("window_attached");
            expect(fs.readFileSync(marker("gpu"), "utf8")).toBe(String(!disabled));
            first.send("run_command", { command: "follow-hint", args: [], buffer_id: null });
            await waitFor("pending");
            // No worker response can arrive until this independent status query succeeds.
            expect(await second.request("daemon_status", {}, 1000)).toMatchObject({
              windows: 1, buffers: 1, live_runtimes: 1, gpu_osr: !disabled,
            });
            expect(await second.request("attach_window", {
              ...attach, initial_urls: ["https://reject.test/", "https://also-rolled-back.test/"],
            })).toMatchObject({ type: "error", message: "create rejected" });
            expect(await second.request("daemon_status")).toMatchObject({
              windows: 1, buffers: 1, live_runtimes: 1,
            });
            first.send("run_command", { command: "list-buffers", args: [], buffer_id: null });
            await first.waitForEvent(e => e.type === "command_result" &&
              String(e.message).includes("list-buffers"), "switch away from pending hints");
            fs.writeFileSync(marker("release"), "");
            await waitFor("cleared");
            expect((await second.request("attach_window", attach)).type).toBe("window_attached");
          } finally {
            first.close();
            second.close();
          }
        }, { engineDir, disableGpuOsr: disabled, configToml: "[general]\ngpu_osr = true\n" });
      } finally {
        fs.rmSync(engineDir, { recursive: true, force: true });
      }
    }, 15_000);
  }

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
