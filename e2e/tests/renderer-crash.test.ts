import { afterAll, beforeAll, describe, expect, test } from "bun:test";
import { startFixtureServer, type FixtureServer } from "../src/fixture-server";
import type { TerminalHarness } from "../src/harness";
import { withSunamiSession } from "../src/sunami";

let fixtures: FixtureServer;

beforeAll(() => {
  fixtures = startFixtureServer();
});

afterAll(() => {
  fixtures.close();
});

function listRendererPids(enginePid: number): number[] {
  const res = Bun.spawnSync(["ps", "-axo", "pid=,ppid=,args="], {
    stdout: "pipe",
    stderr: "pipe",
  });
  if (res.exitCode !== 0) {
    throw new Error(`ps failed with exit ${res.exitCode}: ${res.stderr.toString()}`);
  }
  const byPid = new Map<number, { ppid: number; args: string }>();
  const children = new Map<number, number[]>();
  for (const rawLine of res.stdout.toString().split("\n")) {
    const line = rawLine.trim();
    if (!line) continue;
    const m = /^(\d+)\s+(\d+)\s+(.*)$/.exec(line);
    if (!m) continue;
    const pid = Number.parseInt(m[1], 10);
    const ppid = Number.parseInt(m[2], 10);
    const args = m[3];
    byPid.set(pid, { ppid, args });
    const list = children.get(ppid) ?? [];
    list.push(pid);
    children.set(ppid, list);
  }

  const renderers: number[] = [];
  const queue = [enginePid];
  const seen = new Set<number>();
  while (queue.length > 0) {
    const cur = queue.shift()!;
    if (seen.has(cur) || !byPid.has(cur)) continue;
    seen.add(cur);
    const info = byPid.get(cur)!;
    if (info.args.includes("--type=renderer")) {
      renderers.push(cur);
    }
    for (const child of children.get(cur) ?? []) {
      if (!seen.has(child)) queue.push(child);
    }
  }
  return renderers.sort((a, b) => a - b);
}

async function waitForRendererPids(
  enginePid: number,
  pred: (pids: number[]) => boolean,
  label: string,
  timeoutMs = 10_000,
): Promise<number[]> {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    const pids = listRendererPids(enginePid);
    if (pred(pids)) return pids;
    await Bun.sleep(40);
  }
  throw new Error(
    `Timed out waiting for renderer PIDs (${label}); current=${JSON.stringify(listRendererPids(enginePid))}`,
  );
}

async function expectCleanTerminalRestore(term: TerminalHarness): Promise<void> {
  const after = await term.screen();
  expect(after.modes.altScreen).toBe(false);
  expect(after.modes.mouseTracking).toBe(false);
  expect(after.modes.kittyKeyboard).toBe(0);
  expect(after.modes.cursorVisible).toBe(true);
}

describe("single-page renderer crash isolation E2E", () => {
  test("closing the last private buffer immediately after a crash releases its partition", async () => {
    await withSunamiSession("private-crash-close", async session => {
      const term = await session.open(fixtures.url("/page-a"), { args: ["--private"] });
      await term.waitForText("PageAlpha", 12_000);
      const status = await session.daemonStatus();
      const [renderer] = await waitForRendererPids(status.engine_pid, ids => ids.length === 1, "private page");
      process.kill(renderer, "SIGKILL");
      await term.waitForText("Renderer crashed");
      await term.press("d");
      await term.waitForTextGone("Renderer crashed");
      expect(await session.daemonStatus()).toMatchObject({
        engine_pid: status.engine_pid, engine_alive: true, buffers: 0, live_runtimes: 0,
      });
    });
  }, 25_000);

  test(
    "killing Tab 1 renderer isolates Tab 2, supports [r] reload recovery, and [d] close",
    async () => {
      await withSunamiSession("renderer-crash-isolation", async (session) => {
        const term = await session.open(fixtures.url("/page-a"), {
          profile: "ghostty",
          cols: 100,
          rows: 25,
          cellW: 10,
          cellH: 20,
        });
        await term.waitForText("PageAlpha", 15_000);
        await term.waitForPixel(500, 240, [204, 51, 51], 20, 15_000);

        const st1 = await session.daemonStatus();
        const renderersTab1 = await waitForRendererPids(
          st1.engine_pid,
          (pids) => pids.length === 1,
          "single renderer PID for Tab 1",
        );
        const tab1RendererPid = renderersTab1[0];

        // Open Tab 2 in a split pane on a distinct origin (localhost vs 127.0.0.1) so
        // Chromium isolates renderers and both panes stay visible simultaneously.
        await term.press("ctrl+w");
        await term.press("v");
        await term.waitForText("│");

        const tab2Url = fixtures.url("/page-b").replace("127.0.0.1", "localhost");
        await term.press("O");
        await term.waitForText("Open URL (New Buffer)");
        await term.type(tab2Url);
        await term.press("Enter");
        await term.waitForText("PageBeta");
        await term.waitForText("[2/2]");
        await term.waitForPixel(250, 240, [204, 51, 51], 20);
        await term.waitForPixel(750, 240, [34, 136, 51], 20);

        const renderersBoth = await waitForRendererPids(
          st1.engine_pid,
          (pids) => pids.length >= 2 && pids.includes(tab1RendererPid),
          "distinct renderer PIDs for Tab 1 and Tab 2",
        );
        const tab2RendererPids = renderersBoth.filter((pid) => pid !== tab1RendererPid);
        expect(tab2RendererPids.length).toBeGreaterThanOrEqual(1);
        const tab2RendererPid = tab2RendererPids[0];

        // Focus left pane (Tab 1) and kill only Tab 1's renderer process.
        await term.press("ctrl+w");
        await term.press("h");
        await term.waitForText("[1/2]");
        await term.waitForText("PageAlpha");

        process.kill(tab1RendererPid, "SIGKILL");
        await term.waitForText("Renderer crashed", 10_000);
        await term.waitForText("Press [r] to reload or [d] to close buffer", 10_000);

        // Right pane (Tab 2) remains Live with intact green pixels and untouched PID.
        await term.waitForPixel(750, 240, [34, 136, 51], 20);
        const stCrash1 = await session.daemonStatus();
        expect(stCrash1.engine_alive).toBe(true);
        expect(stCrash1.engine_pid).toBe(st1.engine_pid);
        expect(stCrash1.live_runtimes).toBe(1);
        expect(listRendererPids(st1.engine_pid)).toContain(tab2RendererPid);

        // Press [r] on crashed Tab 1 to reload with a fresh runtime while Tab 2 stays green.
        await term.press("r");
        await term.waitForTextGone("Renderer crashed", 12_000);
        await term.waitForText("PageAlpha", 12_000);
        await term.waitForPixel(250, 240, [204, 51, 51], 20, 12_000);
        await term.waitForPixel(750, 240, [34, 136, 51], 20);

        const stRecovered = await session.daemonStatus();
        expect(stRecovered.live_runtimes).toBe(2);

        const renderersAfterReload = await waitForRendererPids(
          st1.engine_pid,
          (pids) => pids.some((pid) => pid !== tab2RendererPid),
          "new renderer PID spawned for reloaded Tab 1",
        );
        const reloadedTab1Pid = renderersAfterReload.find((pid) => pid !== tab2RendererPid)!;
        expect(reloadedTab1Pid).toBeGreaterThan(1);

        // Crash reloaded Tab 1 again and press [d] to close crashed buffer cleanly.
        process.kill(reloadedTab1Pid, "SIGKILL");
        await term.waitForText("Renderer crashed", 10_000);
        await term.press("d");
        await term.waitForTextGone("Renderer crashed", 10_000);
        await term.waitForText("[1/1]");
        await term.waitForText("PageBeta");
        await term.waitForPixel(250, 240, [34, 136, 51], 20);
        await term.waitForPixel(750, 240, [34, 136, 51], 20);

        const stClosed = await session.daemonStatus();
        expect(stClosed.buffers).toBe(1);
        expect(stClosed.live_runtimes).toBe(1);

        await term.type("ZQ");
        expect((await term.waitForExit()).exitCode).toBe(0);
        expect(await session.waitForDaemonExit()).toBe(0);
        await expectCleanTerminalRestore(term);
      });
    },
    35_000,
  );
});
