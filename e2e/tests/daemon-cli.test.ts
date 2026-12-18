import { Database } from "bun:sqlite";
import { afterAll, beforeAll, describe, expect, test } from "bun:test";
import fs from "node:fs";
import path from "node:path";
import { startFixtureServer, type FixtureServer } from "../src/fixture-server";
import type { TerminalHarness } from "../src/harness";
import { withColdSunamiEnv, withSunamiSession } from "../src/sunami";

let fixtures: FixtureServer;

beforeAll(() => {
  fixtures = startFixtureServer();
});

afterAll(() => {
  fixtures.close();
});

async function waitForFileGone(filePath: string, timeoutMs = 4000): Promise<void> {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    if (!fs.existsSync(filePath)) return;
    await Bun.sleep(25);
  }
  throw new Error(`Timed out waiting for file removal: ${filePath}`);
}

async function expectCleanTerminalRestore(term: TerminalHarness): Promise<void> {
  const after = await term.screen();
  expect(after.modes.altScreen).toBe(false);
  expect(after.modes.mouseTracking).toBe(false);
  expect(after.modes.kittyKeyboard).toBe(0);
  expect(after.modes.cursorVisible).toBe(true);
}

describe("cold daemon lifecycle and CLI E2E", () => {
  test(
    "cold auto-start recovers from stale socket, status/restart/stop manage sunamid",
    async () => {
      await withColdSunamiEnv("cold-daemon-lifecycle", async (cold) => {
        // Stale unowned regular file at socketPath must be cleaned up on cold start.
        fs.writeFileSync(cold.socketPath, "stale-socket-placeholder");

        const term = await cold.open(fixtures.url("/page-a"), { profile: "ghostty" });
        await term.waitForText("PageAlpha", 15_000);
        await term.waitForPixel(400, 240, [204, 51, 51], 20, 15_000);

        const st1 = await cold.daemonStatus();
        expect(st1.pid).toBeGreaterThan(1);
        expect(st1.engine_alive).toBe(true);
        expect(st1.buffers).toBeGreaterThanOrEqual(1);
        expect(st1.windows).toBe(1);

        // Detach window client with ZZ; daemon stays alive.
        await term.type("ZZ");
        expect((await term.waitForExit()).exitCode).toBe(0);
        await expectCleanTerminalRestore(term);

        const afterDetach = await cold.daemonStatus();
        expect(afterDetach.pid).toBe(st1.pid);
        expect(afterDetach.windows).toBe(0);

        // Restart daemon via CLI and confirm a new sunamid PID comes up healthy.
        const restartRes = await cold.runCli(["daemon", "restart"]);
        expect(restartRes.exitCode).toBe(0);
        expect(restartRes.stdout).toContain("sunamid restarted");

        const st2 = await cold.daemonStatus();
        expect(st2.pid).toBeGreaterThan(1);
        expect(st2.pid).not.toBe(st1.pid);
        expect(st2.engine_alive).toBe(true);

        // Stop daemon via CLI and confirm socket removal.
        const stopRes = await cold.runCli(["daemon", "stop"]);
        expect(stopRes.exitCode).toBe(0);
        await waitForFileGone(cold.socketPath);

        const deadStatus = await cold.runCli(["daemon", "status"]);
        expect(deadStatus.exitCode).not.toBe(0);
      });
    },
    35_000,
  );

  test(
    "sunami --private <url> opens [PRIVATE] context with zero disk persistence",
    async () => {
      await withColdSunamiEnv("cli-private-flag", async (cold) => {
        const term = await cold.open(fixtures.url("/page-a"), {
          profile: "ghostty",
          args: ["--private"],
        });

        await term.waitForText("PageAlpha", 15_000);
        await term.waitForText("[PRIVATE]", 15_000);
        await term.waitForPixel(400, 240, [204, 51, 51], 20, 15_000);

        await term.type("ZQ");
        expect((await term.waitForExit()).exitCode).toBe(0);
        await waitForFileGone(cold.socketPath);
        await expectCleanTerminalRestore(term);

        const sessionPath = path.join(cold.dataDir, "session.json");
        if (fs.existsSync(sessionPath)) {
          const saved = fs.readFileSync(sessionPath, "utf8");
          expect(saved).not.toContain("/page-a");
          expect(saved).not.toContain("private");
        }

        const dbPath = path.join(cold.dataDir, "sunami.db");
        if (fs.existsSync(dbPath)) {
          const db = new Database(dbPath, { readonly: true });
          try {
            const rows = db.query("SELECT url FROM visits WHERE url LIKE '%/page-a%'").all();
            expect(rows).toHaveLength(0);
          } finally {
            db.close();
          }
        }
      });
    },
    30_000,
  );

  test(
    "sunami open (foreground, --profile, --private) and sunami cmd --buffer target exact contexts",
    async () => {
      await withSunamiSession("cli-open-and-cmd", async (session) => {
        const term = await session.open(fixtures.url("/modes"), { profile: "ghostty" });
        await term.waitForText("script:ad-loaded", 15_000);
        await term.waitForPixel(500, 240, [255, 255, 255], 20, 15_000);

        const openDefault = await session.runCli(["open", fixtures.url("/page-b")]);
        expect(openDefault.exitCode).toBe(0);
        const parsedDefault = JSON.parse(openDefault.stdout) as {
          ok: boolean;
          data?: { buffer_ids?: number[] };
        };
        expect(parsedDefault.ok).toBe(true);
        expect(parsedDefault.data?.buffer_ids?.length).toBe(1);
        await term.waitForText("PageBeta");
        await term.waitForText("[default]");
        await term.waitForPixel(400, 240, [34, 136, 51], 20);

        const openWork = await session.runCli([
          "open",
          "--profile",
          "work",
          fixtures.url("/page-c"),
        ]);
        expect(openWork.exitCode).toBe(0);
        await term.waitForText("PageGamma");
        await term.waitForText("[work]");
        await term.waitForPixel(400, 240, [34, 85, 204], 20);

        const openPrivate = await session.runCli([
          "open",
          "--private",
          fixtures.url("/page-a"),
        ]);
        expect(openPrivate.exitCode).toBe(0);
        await term.waitForText("PageAlpha");
        await term.waitForText("[PRIVATE]");
        await term.waitForPixel(400, 240, [204, 51, 51], 20);

        // Mutate unfocused buffer #1 (/modes) without disturbing the focused private buffer.
        const cmdRes = await session.runCli([
          "cmd",
          "--buffer",
          "1",
          "toggle-dark-mode",
        ]);
        expect(cmdRes.exitCode).toBe(0);
        const cmdJson = JSON.parse(cmdRes.stdout) as { ok: boolean };
        expect(cmdJson.ok).toBe(true);
        expect((await term.screen()).text).not.toContain("drk");

        // Switch back to buffer #1 and verify dark-mode toggled on it.
        await term.press("b");
        await term.waitForText("Switch Buffer");
        await term.type("/modes");
        await term.press("Enter");
        await term.waitForText("script:ad-loaded");
        await term.waitForText(/\[[^\]]*drk[^\]]*\]/);
        await term.waitFor(async () => {
          const px = await term.pixelAt(500, 240);
          return px && px.r < 80 && px.g < 80 && px.b < 80 ? px : false;
        }, "buffer 1 inverted dark background after targeted cmd");

        await term.type("ZQ");
        expect((await term.waitForExit()).exitCode).toBe(0);
        expect(await session.waitForDaemonExit()).toBe(0);
        await expectCleanTerminalRestore(term);
      });
    },
    35_000,
  );

  test(
    "sunami buffers lists background-queued URLs as JSON before any window opens and matches Switch Buffer",
    async () => {
      interface BufferSummaryJson {
        id: number;
        url: string;
        title: string;
        context:
          | { kind: "profile"; name: string }
          | { kind: "private"; id: string }
          | { kind: "ssh"; host: string; session_id: string };
        lifecycle: { state: string; reason?: string };
        modes: string[];
        is_pinned: boolean;
        is_devtools: boolean;
      }

      interface BufferListJson {
        type: string;
        buffers: BufferSummaryJson[];
      }

      await withColdSunamiEnv("cli-buffers-list", async (cold) => {
        const urlB = fixtures.url("/page-b");
        const urlC = fixtures.url("/page-c");
        const urlA = fixtures.url("/page-a");

        const openDefault = await cold.runCli(["open", "--background", urlB, urlC]);
        expect(openDefault.exitCode).toBe(0);
        const defaultIds = (
          JSON.parse(openDefault.stdout) as { ok: boolean; data?: { buffer_ids?: number[] } }
        ).data?.buffer_ids;
        expect(defaultIds).toHaveLength(2);

        const openWork = await cold.runCli(["open", "--background", "--profile", "work", urlA]);
        expect(openWork.exitCode).toBe(0);
        const workIds = (
          JSON.parse(openWork.stdout) as { ok: boolean; data?: { buffer_ids?: number[] } }
        ).data?.buffer_ids;
        expect(workIds).toHaveLength(1);

        const openPrivate = await cold.runCli(["open", "--background", "--private", urlA]);
        expect(openPrivate.exitCode).toBe(0);
        const privateIds = (
          JSON.parse(openPrivate.stdout) as { ok: boolean; data?: { buffer_ids?: number[] } }
        ).data?.buffer_ids;
        expect(privateIds).toHaveLength(1);

        const listRes = await cold.runCli(["buffers"]);
        expect(listRes.exitCode).toBe(0);
        const parsed = JSON.parse(listRes.stdout) as BufferListJson;
        expect(parsed.type).toBe("buffer_list");
        expect(parsed.buffers).toHaveLength(4);

        const expectedIds = [...defaultIds!, ...workIds!, ...privateIds!];
        expect(parsed.buffers.map((b) => b.id)).toEqual(expectedIds);
        expect(parsed.buffers.map((b) => b.url)).toEqual([urlB, urlC, urlA, urlA]);
        for (const buf of parsed.buffers) {
          expect(buf.lifecycle.state).toBe("unloaded");
          expect(buf.is_pinned).toBe(false);
          expect(buf.is_devtools).toBe(false);
        }
        expect(parsed.buffers[0].context).toEqual({ kind: "profile", name: "default" });
        expect(parsed.buffers[1].context).toEqual({ kind: "profile", name: "default" });
        expect(parsed.buffers[2].context).toEqual({ kind: "profile", name: "work" });
        expect(parsed.buffers[3].context.kind).toBe("private");

        // Querying `sunami buffers` must not wake background buffers or open windows.
        const st = await cold.daemonStatus();
        expect(st.windows).toBe(0);
        expect(st.live_runtimes).toBe(0);
        expect(st.buffers).toBe(4);

        // Next interactive window sees those background buffers under `b` (Switch Buffer).
        const term = await cold.open(urlA, { profile: "ghostty" });
        await term.waitForText("PageAlpha", 15_000);
        await term.waitForPixel(400, 240, [204, 51, 51], 20, 15_000);

        await term.press("b");
        const promptScreen = await term.waitForText("Switch Buffer");
        expect(promptScreen.text).toContain("/page-b");
        expect(promptScreen.text).toContain("/page-c");

        await term.press("Escape");
        await term.waitForTextGone("Switch Buffer");
        await term.type("ZQ");
        expect((await term.waitForExit()).exitCode).toBe(0);
        await waitForFileGone(cold.socketPath);
        await expectCleanTerminalRestore(term);

        // Querying buffers after sunamid stops must fail instead of auto-starting the daemon.
        const stoppedRes = await cold.runCli(["buffers"]);
        expect(stoppedRes.exitCode).not.toBe(0);
        expect(fs.existsSync(cold.socketPath)).toBe(false);
      });
    },
    35_000,
  );
});
