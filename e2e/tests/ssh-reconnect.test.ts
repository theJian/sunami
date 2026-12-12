import { describe, expect, test } from "bun:test";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { withSunamiSession } from "../src/sunami";

function writeExecWrapper(targetPath: string, scriptPath: string): void {
  const execQuoted = process.execPath.replace(/'/g, "'\\''");
  const scriptQuoted = scriptPath.replace(/'/g, "'\\''");
  fs.writeFileSync(targetPath, `#!/bin/sh\nexec '${execQuoted}' '${scriptQuoted}' "$@"\n`);
  fs.chmodSync(targetPath, 0o755);
}

async function waitUntil(
  predicate: () => boolean,
  label: string,
  timeoutMs = 8000,
): Promise<void> {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    if (predicate()) return;
    await Bun.sleep(25);
  }
  throw new Error(`Timed out after ${timeoutMs}ms waiting for: ${label}`);
}

function isStatusMatch(
  disconnected: boolean,
  message: string,
): (ev: Record<string, unknown>) => boolean {
  return (ev) => {
    const sb = ev.status_bar;
    if (typeof sb !== "object" || sb === null) return false;
    const rec = sb as Record<string, unknown>;
    return (
      rec.ssh_disconnected === disconnected &&
      String(rec.echo_message ?? "").includes(message)
    );
  };
}

describe("sunami SSH reconnect E2E", () => {
  test(
    "ssh tunnel disconnect, failed/successful reconnect, reload-no-cache, and worker restart proxy re-apply",
    async () => {
      const fixtureDir = fs.mkdtempSync(path.join(os.tmpdir(), "sunami-ssh-fixture-"));
      try {
        const fakeSsh = path.resolve(import.meta.dir, "../src/fake-ssh.ts");
        writeExecWrapper(path.join(fixtureDir, "ssh"), fakeSsh);

        const servedPath = path.join(fixtureDir, "served");
        const failPath = path.join(fixtureDir, "fail");
        const pidPath = path.join(fixtureDir, "pid");

        await withSunamiSession(
          "ssh-reconnect",
          async (session) => {
            const ipc = await session.connectIpc();
            try {
              ipc.send("attach_window", {
                cols: 80,
                rows: 25,
                cell_w: 10,
                cell_h: 20,
                dpr: 1,
                initial_urls: ["http://127.0.0.1:18765/fixture"],
                context: { kind: "ssh", host: "fixture", session_id: "test" },
                ssh_host: "fixture",
              });

              await waitUntil(
                () => fs.existsSync(servedPath),
                "initial SSH fixture HTTP request served",
                12_000,
              );
              const oldPid = Number.parseInt(fs.readFileSync(servedPath, "utf8").trim(), 10);
              expect(oldPid).toBeGreaterThan(1);

              process.kill(oldPid, "SIGTERM");
              await ipc.waitForEvent(
                isStatusMatch(true, "disconnected"),
                "status_bar ssh_disconnected=true & disconnected",
              );

              fs.writeFileSync(failPath, "");
              ipc.send("run_command", { command: "reconnect-ssh", args: [], buffer_id: null });
              await ipc.waitForEvent(
                isStatusMatch(true, "failed"),
                "status_bar ssh_disconnected=true & failed",
              );

              fs.unlinkSync(failPath);
              ipc.send("run_command", { command: "reconnect-ssh", args: [], buffer_id: null });
              await ipc.waitForEvent(
                isStatusMatch(false, "reconnected"),
                "status_bar ssh_disconnected=false & reconnected",
              );

              ipc.send("run_command", { command: "reload-no-cache", args: [], buffer_id: null });
              await waitUntil(
                () =>
                  fs.existsSync(servedPath) &&
                  fs.readFileSync(servedPath, "utf8").trim() !== String(oldPid),
                "reload-no-cache re-served via reconnected SSH tunnel",
              );
              expect(fs.readFileSync(servedPath, "utf8").trim()).toBe(
                fs.readFileSync(pidPath, "utf8").trim(),
              );

              // A freshly restarted engine worker must inherit active SSH partition proxy routes.
              fs.unlinkSync(servedPath);
              ipc.send("daemon_status");
              const status = await ipc.waitForEvent(
                (ev) => ev.type === "daemon_status_result",
                "daemon_status_result",
              );
              const workerPid = status.engine_pid as number;
              expect(workerPid).toBeGreaterThan(1);
              process.kill(workerPid, "SIGTERM");

              await waitUntil(
                () => fs.existsSync(servedPath),
                "restarted engine worker re-fetched SSH fixture",
                12_000,
              );
              expect(fs.readFileSync(servedPath, "utf8").trim()).toBe(
                fs.readFileSync(pidPath, "utf8").trim(),
              );

              ipc.send("daemon_stop");
              expect(await session.waitForDaemonExit(6000)).toBe(0);
            } finally {
              ipc.close();
            }
          },
          {
            env: {
              SSH_FIXTURE: fixtureDir,
              PATH: `${fixtureDir}${path.delimiter}${process.env.PATH ?? ""}`,
            },
          },
        );
      } finally {
        fs.rmSync(fixtureDir, { recursive: true, force: true });
      }
    },
    30_000,
  );
});
