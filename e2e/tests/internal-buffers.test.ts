import { Database } from "bun:sqlite";
import { afterAll, beforeAll, describe, expect, test } from "bun:test";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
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

async function enableMouseCapture(term: TerminalHarness): Promise<void> {
  await term.press("alt+m");
  await term.waitForText("[M]");
  await term.waitFor(async () => {
    const s = await term.screen();
    return s.modes.mouseTracking && s.modes.mousePixels ? s : false;
  }, "SGR-Pixels mouse capture enabled");
  await term.press("Escape");
  await term.waitForTextGone("Mouse capture enabled");
}

async function runCommand(term: TerminalHarness, cmd: string): Promise<void> {
  await term.press(":");
  await term.waitForText("Execute Command");
  await term.type(cmd);
  await term.press("Enter");
  await term.waitForTextGone("Execute Command");
}

async function waitForOsc52After(
  term: TerminalHarness,
  startIdx: number,
  pred: string | ((s: string) => boolean),
  label = "osc52 payload",
): Promise<{ value: string; nextIdx: number }> {
  return term.waitFor(async () => {
    const entries = await term.osc52();
    for (let i = startIdx; i < entries.length; i++) {
      const val = entries[i]!;
      const ok = typeof pred === "string" ? val === pred : pred(val);
      if (ok) return { value: val, nextIdx: i + 1 };
    }
    return false;
  }, label);
}

async function expectCleanTerminalRestore(term: TerminalHarness): Promise<void> {
  const after = await term.screen();
  expect(after.modes.altScreen).toBe(false);
  expect(after.modes.mouseTracking).toBe(false);
  expect(after.modes.kittyKeyboard).toBe(0);
  expect(after.modes.cursorVisible).toBe(true);
}

function buildLazyTwoTabSessionJson(urlA: string, urlB: string): string {
  return JSON.stringify({
    schema_version: 1,
    buffers: [
      {
        id: 1,
        context: { kind: "profile", name: "default" },
        history: {
          nodes: {
            "1": {
              id: 1,
              parent: null,
              children: [],
              url: urlA,
              title: "PageAlpha",
              visited_at: 1_700_000_001,
              scroll_pos: [0, 0],
            },
          },
          root: 1,
          current: 1,
          next_id: 2,
          last_active_child: {},
        },
        modes: ["blocker-mode"],
        is_pinned: false,
      },
      {
        id: 2,
        context: { kind: "profile", name: "default" },
        history: {
          nodes: {
            "1": {
              id: 1,
              parent: null,
              children: [],
              url: urlB,
              title: "PageBeta",
              visited_at: 1_700_000_002,
              scroll_pos: [0, 0],
            },
          },
          root: 1,
          current: 1,
          next_id: 2,
          last_active_child: {},
        },
        modes: ["blocker-mode"],
        is_pinned: false,
      },
    ],
    windows: [
      {
        context: { kind: "profile", name: "default" },
        layout: { Buffer: { id: 1, focused: true } },
      },
    ],
    active_buffer_id: 1,
  });
}

describe("internal buffer actions and private downloads E2E", () => {
  test(
    "*Buffers* (d, y, s wake Unloaded/Suspended), *History-Tree* (y), and mouse wheel in *Help*/*Bindings*",
    async () => {
      await withSunamiSession(
        "internal-buffers-actions",
        async (session) => {
          const term = await session.open([], {
            profile: "ghostty",
            cols: 120,
            rows: 25,
          });
          await term.waitForText("PageAlpha", 15_000);
          await term.waitForPixel(400, 240, [204, 51, 51], 20, 15_000);

          let oscIdx = 0;

          // *Buffers*: buffer #1 is Live and buffer #2 starts Unloaded under lazy restore.
          await term.press("B");
          await term.waitForText("ID    STATE");
          await term.waitForText("Live");
          await term.waitForText("Unloaded");

          // Highlight buffer #2 (header=0, sep=1, #1=2, #2=3), yank URL (y), and wake Unloaded via (s).
          await term.type("jjj");
          await term.press("y");
          const yankedBuf = await waitForOsc52After(
            term,
            oscIdx,
            fixtures.url("/page-b"),
            "*Buffers* yanked URL",
          );
          oscIdx = yankedBuf.nextIdx;

          await term.press("s");
          await term.waitForText("PageBeta", 10_000);
          await term.waitForPixel(400, 240, [34, 136, 51], 20);

          // Open buffer #3 (/page-c), then suspend and re-wake Suspended buffer #2 via *Buffers* (s).
          await term.press("O");
          await term.waitForText("Open URL (New Buffer)");
          await term.type(fixtures.url("/page-c"));
          await term.press("Enter");
          await term.waitForTextGone("Open URL (New Buffer)");
          await term.waitForText("PageGamma");

          await term.press("B");
          await term.waitForText("ID    STATE");
          await term.type("jjj"); // #2
          await term.press("s");
          await term.waitForText("Suspended");

          await term.press("s");
          await term.waitForText("PageBeta", 10_000);
          await term.waitForPixel(400, 240, [34, 136, 51], 20);

          // *Buffers* delete (d) deletes highlighted buffer #3 (line 4).
          await term.press("B");
          await term.waitForText("ID    STATE");
          await term.type("jjjj"); // #3
          await term.press("d");
          await term.waitForTextGone("/page-c");
          expect((await session.daemonStatus()).buffers).toBe(2);
          await term.press("q");
          await term.waitForTextGone("ID    STATE");
          await term.waitForText("PageBeta");

          // Build a 2-node history tree on buffer #2 (/page-b -> /page-c) and yank root node in *History-Tree* (y).
          await term.press("o");
          await term.waitForText("Open URL");
          await term.type(fixtures.url("/page-c"));
          await term.press("Enter");
          await term.waitForTextGone("Open URL");
          await term.waitForText("PageGamma");

          await term.type("gt");
          await term.waitForText("History Tree for Buffer");
          await term.type("jjj"); // header=0, subheader=1, blank=2, root=/page-b=3
          await term.press("y");
          const yankedHist = await waitForOsc52After(
            term,
            oscIdx,
            fixtures.url("/page-b"),
            "*History-Tree* yanked node URL",
          );
          oscIdx = yankedHist.nextIdx;
          await term.press("q");
          await term.waitForTextGone("History Tree for Buffer");
          await term.waitForText("PageGamma");

          // Mouse wheel scrolling in *Help* and *Bindings*.
          await enableMouseCapture(term);
          await runCommand(term, "help");
          await term.waitForText("Sunami Help");

          await term.mouseWheel("down", 10, { col: 20, row: 10 });
          await term.waitForTextGone("Sunami Help");
          await term.press("y");
          const yankedCmd = await waitForOsc52After(
            term,
            oscIdx,
            (s) => /^[a-z0-9-]+$/.test(s),
            "*Help* yanked command name after mouse wheel scroll",
          );
          oscIdx = yankedCmd.nextIdx;

          await term.mouseWheel("up", 10, { col: 20, row: 10 });
          await term.waitForText("Sunami Help");

          await runCommand(term, "describe-bindings");
          await term.waitForText("KEY SEQUENCE");
          await term.mouseWheel("down", 12, { col: 20, row: 10 });
          await term.waitForTextGone("KEY SEQUENCE");
          await term.press("q");
          await term.waitForText("PageGamma");

          await term.type("ZQ");
          expect((await term.waitForExit()).exitCode).toBe(0);
          expect(await session.waitForDaemonExit()).toBe(0);
          await expectCleanTerminalRestore(term);
        },
        {
          sessionJson: buildLazyTwoTabSessionJson(
            fixtures.url("/page-a"),
            fixtures.url("/page-b"),
          ),
          configToml: "[clipboard]\nosc52 = true\n",
          env: { SUNAMI_MEMORY_CLIPBOARD: "1" },
        },
      );
    },
    35_000,
  );

  test(
    "*Downloads* y yanks full save_path and Private downloads cancel/retry cleanly with zero SQLite rows",
    async () => {
      const dlHome = fs.mkdtempSync(path.join(os.tmpdir(), "sunami-t19-dl-"));
      fs.mkdirSync(path.join(dlHome, "Downloads"), { recursive: true });

      try {
        await withSunamiSession(
          "internal-buffers-private-downloads",
          async (session) => {
            const term = await session.open(fixtures.url("/download-page"), {
              profile: "ghostty",
              cols: 120,
              rows: 25,
              args: ["--private"],
            });
            await term.waitForText("[PRIVATE]", 15_000);
            await term.waitForText("Downloads", 15_000);
            await term.waitForPixel(400, 240, [51, 68, 85], 20, 15_000);

            await term.press("f");
            await term.waitForText("Follow Hint");
            await term.type(" Slow Download");
            await term.waitForText("Slow Download");
            await term.press("Enter");
            await term.waitForTextGone("Follow Hint");

            await runCommand(term, "list-downloads");
            await term.waitForText("PROGRESS");
            await term.waitForText("test-dl.txt");
            await term.waitForText("InProgress");

            // Highlight first download row (line 2), yank full save_path via (y), cancel (x), then retry (r).
            await term.type("jj");
            await term.press("y");
            const yankedPath = await waitForOsc52After(
              term,
              0,
              (s) => s.includes("test-dl.txt"),
              "*Downloads* yanked save_path",
            );
            expect(path.isAbsolute(yankedPath.value)).toBe(true);
            expect(yankedPath.value.startsWith(path.join(dlHome, "Downloads"))).toBe(true);
            expect(yankedPath.value.endsWith("test-dl.txt")).toBe(true);

            await term.press("x");
            await term.waitForText("Cancelled");

            await term.press("r");
            await term.waitForText("Completed", 10_000);

            const dlFiles = fs.readdirSync(path.join(dlHome, "Downloads"));
            expect(dlFiles.some((f) => f.includes("test-dl"))).toBe(true);

            const dbPath = path.join(session.dataDir, "sunami.db");
            expect(fs.existsSync(dbPath)).toBe(true);
            const db = new Database(dbPath, { readonly: true });
            try {
              const row = db
                .query("SELECT COUNT(*) AS cnt FROM downloads")
                .get() as { cnt: number };
              expect(row.cnt).toBe(0);
            } finally {
              db.close();
            }

            await term.type("ZQ");
            expect((await term.waitForExit()).exitCode).toBe(0);
            expect(await session.waitForDaemonExit()).toBe(0);
            await expectCleanTerminalRestore(term);
          },
          {
            configToml: "[clipboard]\nosc52 = true\n",
            env: { HOME: dlHome, SUNAMI_MEMORY_CLIPBOARD: "1" },
          },
        );
      } finally {
        fs.rmSync(dlHome, { recursive: true, force: true });
      }
    },
    30_000,
  );
});
