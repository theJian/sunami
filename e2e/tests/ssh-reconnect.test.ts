import { describe, expect, test } from "bun:test";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import type { TerminalHarness } from "../src/harness";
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
  timeoutMs = 10_000,
): Promise<void> {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    if (predicate()) return;
    await Bun.sleep(25);
  }
  throw new Error(`Timed out after ${timeoutMs}ms waiting for: ${label}`);
}

async function runPromptCommand(term: TerminalHarness, cmd: string): Promise<void> {
  await term.press(":");
  await term.waitForText("Execute Command");
  await term.type(cmd);
  await term.press("Enter");
}

function isPidAlive(pid: number): boolean {
  if (!Number.isInteger(pid) || pid <= 1) return false;
  try {
    process.kill(pid, 0);
    return true;
  } catch {
    return false;
  }
}

describe("sunami SSH reconnect E2E", () => {
  test(
    "ssh tunnel disconnect, failed/successful reconnect, reload-no-cache, and worker restart proxy re-apply via real TTY",
    async () => {
      const fixtureDir = fs.mkdtempSync(path.join(os.tmpdir(), "sunami-ssh-fixture-"));
      const trackedPids = new Set<number>();
      try {
        const fakeSsh = path.resolve(import.meta.dir, "../src/fake-ssh.ts");
        writeExecWrapper(path.join(fixtureDir, "ssh"), fakeSsh);

        const servedPath = path.join(fixtureDir, "served");
        const failPath = path.join(fixtureDir, "fail");
        const pidPath = path.join(fixtureDir, "pid");

        await withSunamiSession(
          "ssh-reconnect",
          async (session) => {
            const term = await session.open("http://127.0.0.1:18765/fixture", {
              profile: "ghostty",
              args: ["--ssh", "fixture"],
              cols: 100,
              rows: 25,
              cellW: 10,
              cellH: 20,
            });

            await term.waitForText("[ssh:fixture]", 15_000);
            await waitUntil(
              () => fs.existsSync(servedPath),
              "initial SSH fixture HTTP request served",
              12_000,
            );
            const oldPid = Number.parseInt(fs.readFileSync(servedPath, "utf8").trim(), 10);
            expect(oldPid).toBeGreaterThan(1);
            trackedPids.add(oldPid);

            await term.waitForText(`SshFixture:${oldPid}`, 12_000);
            await term.waitForPixel(400, 240, [34, 153, 102], 20, 12_000);

            process.kill(oldPid, "SIGTERM");
            await term.waitForText("[SSH DISCONNECTED]", 12_000);

            fs.writeFileSync(failPath, "");
            await runPromptCommand(term, "reconnect-ssh");
            await term.waitForText("SSH reconnect failed", 10_000);
            expect((await term.screen()).text).toContain("[SSH DISCONNECTED]");

            fs.unlinkSync(failPath);
            await runPromptCommand(term, "reconnect-ssh");
            await term.waitForText("SSH tunnel reconnected", 10_000);
            await term.waitForTextGone("[SSH DISCONNECTED]", 10_000);

            await term.press("R");
            await waitUntil(
              () =>
                fs.existsSync(servedPath) &&
                fs.readFileSync(servedPath, "utf8").trim() !== String(oldPid),
              "reload-no-cache re-served via reconnected SSH tunnel",
            );
            const newPid = Number.parseInt(fs.readFileSync(servedPath, "utf8").trim(), 10);
            trackedPids.add(newPid);
            expect(String(newPid)).toBe(fs.readFileSync(pidPath, "utf8").trim());
            await term.waitForText(`SshFixture:${newPid}`, 10_000);
            await term.waitForPixel(400, 240, [34, 153, 102], 20);

            // A freshly restarted engine worker must inherit active SSH partition proxy routes.
            fs.unlinkSync(servedPath);
            const status = await session.daemonStatus();
            expect(status.engine_pid).toBeGreaterThan(1);
            process.kill(status.engine_pid, "SIGTERM");

            await term.waitForText("Engine restored", 12_000);
            await waitUntil(
              () => fs.existsSync(servedPath),
              "restarted engine worker re-fetched SSH fixture",
              12_000,
            );
            expect(fs.readFileSync(servedPath, "utf8").trim()).toBe(String(newPid));
            await term.waitForPixel(400, 240, [34, 153, 102], 20, 12_000);

            await runPromptCommand(term, "delete-current-buffer");
            await waitUntil(() => !isPidAlive(newPid), "last buffer released its SSH tunnel");
            const afterDelete = await session.daemonStatus();
            expect(afterDelete.pid).toBe(status.pid);
            expect(afterDelete.ssh_tunnels).toBe(0);

            await term.type("ZQ");
            const exited = await term.waitForExit();
            expect(exited.exitCode).toBe(0);
            expect(await session.waitForDaemonExit(6000)).toBe(0);

            const after = await term.screen();
            expect(after.modes.altScreen).toBe(false);
            expect(after.modes.mouseTracking).toBe(false);
            expect(after.modes.kittyKeyboard).toBe(0);
            expect(after.modes.cursorVisible).toBe(true);

            await waitUntil(() => !isPidAlive(newPid), "SSH tunnel process exited cleanly");
          },
          {
            env: {
              SSH_FIXTURE: fixtureDir,
              PATH: `${fixtureDir}${path.delimiter}${process.env.PATH ?? ""}`,
            },
          },
        );
      } finally {
        for (const pid of trackedPids) {
          if (isPidAlive(pid)) {
            try {
              process.kill(pid, "SIGKILL");
            } catch {
              // ignore already-exited PID
            }
          }
        }
        fs.rmSync(fixtureDir, { recursive: true, force: true });
      }
    },
    35_000,
  );
});
