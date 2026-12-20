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

async function expectCleanTerminalRestore(term: TerminalHarness): Promise<void> {
  const after = await term.screen();
  expect(after.modes.altScreen).toBe(false);
  expect(after.modes.mouseTracking).toBe(false);
  expect(after.modes.kittyKeyboard).toBe(0);
  expect(after.modes.cursorVisible).toBe(true);
}

async function quitCleanly(term: TerminalHarness, waitDaemonExit: () => Promise<number>): Promise<void> {
  await term.type("ZQ");
  const exited = await term.waitForExit();
  expect(exited.exitCode).toBe(0);
  expect(await waitDaemonExit()).toBe(0);
  await expectCleanTerminalRestore(term);
}

describe("sunami tabs, history tree, splits, and isolation E2E", () => {
  test(
    "tab lifecycle: O open, [b/]b cycle, b switch, *Buffers* s suspend/wake, D close, u reopen, and M-o batch delete",
    async () => {
      await withSunamiSession("tabs-lifecycle", async (session) => {
        const term = await session.open(fixtures.url("/page-a"), { profile: "ghostty" });
        await term.waitForText("PageAlpha", 15_000);
        await term.waitForPixel(400, 240, [204, 51, 51], 20, 15_000);

        await term.press("O");
        await term.waitForText("Open URL (New Buffer)");
        await term.type(fixtures.url("/page-b"));
        await term.press("Enter");
        await term.waitForText("PageBeta");
        await term.waitForText("[2/2]");
        await term.waitForPixel(400, 240, [34, 136, 51], 20);

        await term.press("O");
        await term.waitForText("Open URL (New Buffer)");
        await term.type(fixtures.url("/page-c"));
        await term.press("Enter");
        await term.waitForText("PageGamma");
        await term.waitForText("[3/3]");
        await term.waitForPixel(400, 240, [34, 85, 204], 20);

        // Cycle buffers with [b and ]b.
        await term.type("[b");
        await term.waitForText("[2/3]");
        await term.waitForPixel(400, 240, [34, 136, 51], 20);

        await term.type("]b");
        await term.waitForText("[3/3]");
        await term.waitForPixel(400, 240, [34, 85, 204], 20);

        // Switch directly via Prompt Buffer (b).
        await term.press("b");
        await term.waitForText("Switch Buffer");
        await term.type("Alpha");
        await term.press("Enter");
        await term.waitForText("[1/3]");
        await term.waitForPixel(400, 240, [204, 51, 51], 20);

        // *Buffers* (B): suspend /page-b with 's' and wake with Enter.
        await term.press("B");
        await term.waitForText("CONTEXT");
        await term.type("jjj"); // header(0), separator(1), buf1(2), buf2(3)
        await term.press("s");
        await term.waitForText("Suspended");
        expect((await session.daemonStatus()).live_runtimes).toBe(2);

        await term.press("Enter");
        await term.waitForText("PageBeta");
        await term.waitForPixel(400, 240, [34, 136, 51], 20);
        expect((await session.daemonStatus()).live_runtimes).toBe(3);

        // Enter cancels by default, leaving the live page intact.
        await term.press("D");
        const question = `Delete buffer? ${new URL(fixtures.baseUrl).hostname} (y or n)`;
        const prompt = await term.waitForText(question);
        const lines = prompt.text.trimEnd().split("\n");
        expect(lines.at(-2)?.trim()).toBe(question);
        expect(lines.at(-1)).toContain("[PROMPT] PageBeta");
        await term.press("Enter");
        await term.waitForTextGone("Delete buffer?");
        expect((await session.daemonStatus()).live_runtimes).toBe(3);

        // Confirm deletion and reopen the closed buffer.
        await term.press("D");
        await term.waitForText(question);
        await term.press("y");
        await term.waitForText("/2]");
        await term.press("u");
        await term.waitForText("PageBeta");
        await term.waitForText("[3/3]");
        await term.waitForPixel(400, 240, [34, 136, 51], 20);

        // Batch delete via b -> Tab mark -> M-o -> Delete Selected Buffer(s).
        await term.press("b");
        await term.waitForText("Switch Buffer");
        await term.type("Beta");
        await term.press("Tab");
        await term.press("alt+o");
        await term.waitForText("Delete Selected Buffer");
        await term.press("Down");
        await term.press("Enter");
        await term.waitForText("/2]");

        await quitCleanly(term, () => session.waitForDaemonExit());
      });
    },
    30_000,
  );

  test(
    "branching history tree: H/L, gH forward branches query, and gt *History-Tree* jump",
    async () => {
      await withSunamiSession("tabs-history-tree", async (session) => {
        const term = await session.open(fixtures.url("/page-a"), { profile: "ghostty" });
        await term.waitForText("PageAlpha", 15_000);
        await term.waitForPixel(400, 240, [204, 51, 51], 20, 15_000);

        // Alpha -> Beta
        await term.press("o");
        await term.waitForText("Open URL");
        await term.type(fixtures.url("/page-b"));
        await term.press("Enter");
        await term.waitForText("PageBeta");
        await term.waitForPixel(400, 240, [34, 136, 51], 20);

        // H back to Alpha, then visit Gamma to create a branch.
        await term.press("H");
        await term.waitForText("PageAlpha");
        await term.waitForPixel(400, 240, [204, 51, 51], 20);

        await term.press("o");
        await term.waitForText("Open URL");
        await term.type(fixtures.url("/page-c"));
        await term.press("Enter");
        await term.waitForText("PageGamma");
        await term.waitForPixel(400, 240, [34, 85, 204], 20);

        // H -> L follows last active branch (Gamma).
        await term.press("H");
        await term.waitForPixel(400, 240, [204, 51, 51], 20);
        await term.press("L");
        await term.waitForPixel(400, 240, [34, 85, 204], 20);

        // H -> gH lists both Beta and Gamma branches; select Beta.
        await term.press("H");
        await term.waitForPixel(400, 240, [204, 51, 51], 20);
        await term.type("gH");
        await term.waitForText("Forward History Branches");
        await term.waitForText("PageBeta");
        await term.waitForText("PageGamma");
        await term.type("Beta");
        await term.press("Enter");
        await term.waitForText("PageBeta");
        await term.waitForPixel(400, 240, [34, 136, 51], 20);

        // gt opens *History-Tree* with tree connectors and lets Enter jump to Gamma.
        await term.type("gt");
        await term.waitForText("History Tree");
        await term.waitForText("├─");
        await term.waitForText("└─");
        await term.press("G"); // bottom row is PageGamma
        await term.press("Enter");
        await term.waitForText("PageGamma");
        await term.waitForPixel(400, 240, [34, 85, 204], 20);

        await quitCleanly(term, () => session.waitForDaemonExit());
      });
    },
    30_000,
  );

  test(
    "split panes: C-w v/s, C-w h/l focus, C-w = balance, C-w q resize recovery, and C-w o",
    async () => {
      await withSunamiSession("tabs-split-panes", async (session) => {
        const term = await session.open(fixtures.url("/page-a"), { profile: "ghostty" });
        await term.waitForText("PageAlpha", 15_000);
        await term.waitForPixel(400, 240, [204, 51, 51], 20, 15_000);

        // Vertical split -> navigate right pane to /page-c while left stays /page-a.
        await term.press("ctrl+w");
        await term.press("v");
        await term.waitForText("│");

        await term.press("O");
        await term.waitForText("Open URL (New Buffer)");
        await term.type(fixtures.url("/page-c"));
        await term.press("Enter");
        await term.waitForText("PageGamma");
        await term.waitForPixel(200, 240, [204, 51, 51], 20);
        await term.waitForPixel(600, 240, [34, 85, 204], 20);

        // Move focus left and right.
        await term.press("ctrl+w");
        await term.press("h");
        await term.waitForText("PageAlpha");
        await term.press("ctrl+w");
        await term.press("l");
        await term.waitForText("PageGamma");

        // Horizontal split on right pane (3 panes total), balance, then close bottom-right with C-w q.
        await term.press("ctrl+w");
        await term.press("s");
        await term.waitForText("─");
        await term.waitForPlacement((ps) => ps.length >= 3, "three placements after nested split");

        await term.press("ctrl+w");
        await term.press("=");
        await term.press("ctrl+w");
        await term.press("q");
        await term.waitForTextGone("─");
        // Surviving right pane must reclaim full 480px height via viewport ownership transfer.
        await term.waitForPixel(600, 420, [34, 85, 204], 20);

        // Close other panes leaving single full-width pane.
        await term.press("ctrl+w");
        await term.press("o");
        await term.waitForTextGone("│");
        await term.waitForPlacement(
          (ps) => ps.length === 1 && ps[0].pixelWidth === 800 && ps[0].pixelHeight === 480,
          "single 800x480 placement after close-other-panes",
        );
        await term.waitForPixel(200, 240, [34, 85, 204], 20);

        await quitCleanly(term, () => session.waitForDaemonExit());
      });
    },
    30_000,
  );

  test(
    "profiles, private isolation, popup storage inheritance, and lazy session restore",
    async () => {
      const persistRoot = fs.mkdtempSync(path.join(os.tmpdir(), "sunami-persist-e2e-"));
      const dataDir = path.join(persistRoot, "data");
      const configDir = path.join(persistRoot, "config");

      try {
        // Session 1: isolated profile, popup inheritance, private non-persistence, multi-tab save.
        await withSunamiSession(
          "tabs-profiles-session-1",
          async (session) => {
            const termWork = await session.open(fixtures.url("/storage?set=work"), {
              profile: "ghostty",
              args: ["--profile", "work"],
            });
            await termWork.waitForText("[work]", 15_000);
            await termWork.waitForText("tag:work");

            const termDef = await session.open(fixtures.url("/storage"), { profile: "ghostty" });
            await termDef.waitForText("[default]", 15_000);
            await termDef.waitForText("tag:none");

            await termWork.type("ZZ");
            expect((await termWork.waitForExit()).exitCode).toBe(0);
            await expectCleanTerminalRestore(termWork);

            // Popup inherits parent cookies & window.opener, then closes cleanly.
            await termDef.press("f");
            await termDef.waitForText("Follow Hint");
            await termDef.type(" Open");
            await termDef.press("Enter");
            await termDef.waitForText("popup-ok:sid=parent123");

            // Private buffer shows [PRIVATE], leaves zero traces in session.json / SQLite.
            await termDef.press(":");
            await termDef.waitForText("Execute Command");
            await termDef.type("new-private-buffer");
            await termDef.press("Enter");
            await termDef.waitForText("[PRIVATE]");
            await termDef.press("o");
            await termDef.waitForText("Open URL");
            await termDef.type(fixtures.url("/page-b"));
            await termDef.press("Enter");
            await termDef.waitForText("PageBeta");
            await termDef.waitForPixel(400, 240, [34, 136, 51], 20);

            await termDef.press("D");
            await termDef.waitForText("[PRIVATE] Cannot reopen");
            await termDef.press("y");
            await termDef.waitForText("popup-ok:sid=parent123");

            // Open two additional persisted tabs in default profile.
            await termDef.press("O");
            await termDef.waitForText("Open URL (New Buffer)");
            await termDef.type(fixtures.url("/page-a"));
            await termDef.press("Enter");
            await termDef.waitForText("PageAlpha");

            await termDef.press("O");
            await termDef.waitForText("Open URL (New Buffer)");
            await termDef.type(fixtures.url("/page-c"));
            await termDef.press("Enter");
            await termDef.waitForText("PageGamma");
            await termDef.waitForPixel(400, 240, [34, 85, 204], 20);

            await quitCleanly(termDef, () => session.waitForDaemonExit());
          },
          { dataDir, configDir },
        );

        const savedJson = fs.readFileSync(path.join(dataDir, "session.json"), "utf8");
        expect(savedJson).not.toContain("/page-b");
        expect(savedJson).not.toContain("private");

        const db = new Database(path.join(dataDir, "sunami.db"), { readonly: true });
        try {
          const privRows = db
            .query("SELECT url FROM visits WHERE url LIKE '%/page-b%'")
            .all();
          expect(privRows).toHaveLength(0);
          const pubRows = db
            .query("SELECT url FROM visits WHERE url LIKE '%/page-c%'")
            .all();
          expect(pubRows.length).toBeGreaterThan(0);
        } finally {
          db.close();
        }

        // Session 2: lazy restore wakes only the visible buffer while others stay Unloaded.
        await withSunamiSession(
          "tabs-profiles-session-2",
          async (session2) => {
            const restored = await session2.open("", { profile: "ghostty" });
            await restored.waitForText("PageGamma", 15_000);
            await restored.waitForPixel(400, 240, [34, 85, 204], 20, 15_000);

            const st = await session2.daemonStatus();
            expect(st.buffers).toBe(4);
            expect(st.live_runtimes).toBe(1);

            await restored.press("B");
            await restored.waitForText("Unloaded");
            await restored.press("q");
            await restored.waitForTextGone("CONTEXT");

            await quitCleanly(restored, () => session2.waitForDaemonExit());
          },
          { dataDir, configDir },
        );
      } finally {
        fs.rmSync(persistRoot, { recursive: true, force: true });
      }
    },
    45_000,
  );
});
