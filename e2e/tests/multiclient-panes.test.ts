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

async function expectCleanTerminalRestore(term: TerminalHarness): Promise<void> {
  const after = await term.screen();
  expect(after.modes.altScreen).toBe(false);
  expect(after.modes.mouseTracking).toBe(false);
  expect(after.modes.kittyKeyboard).toBe(0);
  expect(after.modes.cursorVisible).toBe(true);
}

describe("shared-buffer viewport ownership, split focus, and Emacs E2E", () => {
  test("a final small paint reaches both native and scaled viewers", async () => {
    await withSunamiSession("scaled-final-paint", async session => {
      const scaled = await session.open(fixtures.url("/partial-reflow"), { cols: 100, rows: 31 });
      await scaled.waitForText("geom:", 12_000);
      const owner = await session.open("", { cols: 80, rows: 25 });
      await owner.waitForPixel(80, 80, [30, 100, 230], 20);
      await scaled.waitForPixel(100, 100, [30, 100, 230], 20);
      await enableMouseCapture(owner);
      await owner.mouseClick({ xPx: 80, yPx: 80 });
      await owner.waitForPixel(80, 80, [34, 170, 68], 20);
      await scaled.waitForPixel(100, 100, [34, 170, 68], 20);
    });
  }, 25_000);

  test("a paused viewer has bounded frames and catches up after animation stops", async () => {
    await withSunamiSession("paused-viewer", async session => {
      const live = await session.open(fixtures.url("/anim"));
      await live.waitForText("anim:", 12_000);
      const slow = await session.open("");
      await slow.waitForText("anim:");
      await slow.waitForPlacement(ps => ps.length > 0, "initial shared page");
      const before = await session.daemonStatus();
      await slow.signal("SIGSTOP");
      try {
        const deadline = Date.now() + 5000;
        let status = await session.daemonStatus();
        while (status.frames_deferred <= before.frames_deferred + 5 && Date.now() < deadline) {
          await Bun.sleep(50);
          status = await session.daemonStatus();
        }
        expect(status.frames_deferred).toBeGreaterThan(before.frames_deferred + 5);
        expect(status.frames_in_flight).toBeLessThanOrEqual(6);
        expect(status.frame_bytes_in_flight).toBeLessThanOrEqual(6 * 800 * 480 * 4);
        await live.press("o");
        await live.waitForText("Open URL", 1500);
        await live.type(fixtures.url("/page-b"));
        await live.press("Enter");
        await live.waitForText("PageBeta");
        await live.waitForPixel(400, 240, [34, 136, 51], 20);
      } finally {
        await slow.signal("SIGCONT");
      }
      await slow.waitForText("PageBeta");
      await slow.waitForPixel(400, 240, [34, 136, 51], 20);
    });
  }, 30_000);

  test(
    "two clients of differing dimensions transfer viewport_owner and resize Chromium frames",
    async () => {
      await withSunamiSession("multiclient-viewport-owner", async (session) => {
        const term1 = await session.open(fixtures.url("/page-a"), {
          profile: "ghostty",
          cols: 100,
          rows: 30,
          cellW: 10,
          cellH: 20,
        });
        await term1.waitForPlacement(
          (ps) => ps.some((p) => p.imageWidth === 1000 && p.imageHeight === 580),
          "term1 receives 1000x580 frame",
          15_000,
        );
        await term1.waitForPixel(500, 290, [204, 51, 51], 20, 15_000);

        const term2 = await session.open("", {
          profile: "ghostty",
          cols: 60,
          rows: 20,
          cellW: 10,
          cellH: 20,
        });
        await term2.waitForPlacement(
          (ps) => ps.some((p) => p.imageWidth === 600 && p.imageHeight === 380),
          "term2 becomes viewport_owner on attach and resizes shared buffer to 600x380",
          12_000,
        );
        await term2.waitForPixel(300, 190, [204, 51, 51], 20);

        await term2.type("ZZ");
        expect((await term2.waitForExit()).exitCode).toBe(0);
        await expectCleanTerminalRestore(term2);
        await term1.waitForPlacement(
          ps => ps.some(p => p.imageWidth === 1000 && p.imageHeight === 580),
          "detaching the owner restores the surviving client's surface without input",
        );
        const term3 = await session.open("", { cols: 60, rows: 20 });
        await term3.waitForPixel(300, 190, [204, 51, 51], 20);

        // Re-focus buffer in term1 so viewport_owner transfers back to term1 (1000x580).
        await term1.press("b");
        await term1.waitForText("Switch Buffer");
        await term1.press("Enter");
        await term1.waitForPlacement(
          (ps) => ps.some((p) => p.imageWidth === 1000 && p.imageHeight === 580),
          "term1 reclaims viewport_owner and resizes shared buffer back to 1000x580",
          12_000,
        );

        await term3.type("ZZ");
        expect((await term3.waitForExit()).exitCode).toBe(0);
        await expectCleanTerminalRestore(term3);

        await term1.type("ZQ");
        expect((await term1.waitForExit()).exitCode).toBe(0);
        expect(await session.waitForDaemonExit()).toBe(0);
        await expectCleanTerminalRestore(term1);
      });
    },
    35_000,
  );

  test(
    "vertical split C-w j/k, SGR-Pixels click pane focus, and split viewport_owner transfer",
    async () => {
      await withSunamiSession("split-mouse-focus-owner", async (session) => {
        const term = await session.open(fixtures.url("/page-a"), {
          profile: "ghostty",
          cols: 80,
          rows: 25,
          cellW: 10,
          cellH: 20,
        });
        await term.waitForText("PageAlpha", 15_000);
        await term.waitForPixel(400, 240, [204, 51, 51], 20, 15_000);

        // Horizontal split -> open /page-b in bottom pane.
        await term.press("ctrl+w");
        await term.press("s");
        await term.waitForText("─");
        await term.waitForPlacement((ps) => ps.length >= 2, "two panes after C-w s");

        await term.press("O");
        await term.waitForText("Open URL (New Buffer)");
        await term.type(fixtures.url("/page-b"));
        await term.press("Enter");
        await term.waitForText("PageBeta");
        await term.waitForPixel(400, 100, [204, 51, 51], 20);
        await term.waitForPixel(400, 380, [34, 136, 51], 20);

        // Vertical split focus with C-w k and C-w j.
        await term.press("ctrl+w");
        await term.press("k");
        await term.waitForText("PageAlpha");
        await term.press("ctrl+w");
        await term.press("j");
        await term.waitForText("PageBeta");

        // Mouse click on unfocused pane focuses it and updates the global status bar.
        await enableMouseCapture(term);
        await term.mouseClick({ xPx: 400, yPx: 100 });
        await term.waitForText("PageAlpha");
        await term.mouseClick({ xPx: 400, yPx: 380 });
        await term.waitForText("PageBeta");

        // Asymmetric shared-buffer split: left pane (full 480px height) vs bottom-right (~220px height).
        await term.press("ctrl+w");
        await term.press("o");
        await term.waitForTextGone("─");
        await term.press("ctrl+w");
        await term.press("v");
        await term.waitForText("│");
        await term.press("ctrl+w");
        await term.press("s");
        await term.waitForText("─");

        await term.waitForPlacement(
          (ps) => ps.length >= 3 && ps.some((p) => p.imageHeight <= 260),
          "bottom-right shared pane owns viewport with smaller height",
          12_000,
        );

        // Clicking left pane transfers viewport_owner and resizes PageBeta frame up to 480px.
        await term.mouseClick({ xPx: 200, yPx: 240 });
        await term.waitForPlacement(
          (ps) => ps.some((p) => p.imageHeight === 480),
          "left shared pane reclaims viewport_owner at 480px height",
          12_000,
        );

        // Clicking bottom-right pane transfers viewport_owner back to the smaller pane.
        await term.mouseClick({ xPx: 600, yPx: 380 });
        await term.waitForPlacement(
          (ps) => ps.every((p) => p.imageHeight <= 260),
          "bottom-right shared pane reclaims viewport_owner at <= 260px height",
          12_000,
        );

        await term.type("ZQ");
        expect((await term.waitForExit()).exitCode).toBe(0);
        expect(await session.waitForDaemonExit()).toBe(0);
        await expectCleanTerminalRestore(term);
      });
    },
    35_000,
  );

  test(
    "remaining Emacs scheme bindings: C-x 2, C-x 1, C-s, C-r, C-g, M-g, C-x b, C-x C-b",
    async () => {
      await withSunamiSession(
        "emacs-remaining-bindings",
        async (session) => {
          const term = await session.open(fixtures.url("/forms"), { profile: "ghostty" });
          await term.waitForText("Forms", 15_000);
          await term.waitForPixel(600, 240, [242, 242, 242], 20, 15_000);

          await term.press("ctrl+x");
          await term.press("2");
          await term.waitForText("─");
          await term.waitForPlacement((ps) => ps.length >= 2, "two panes after C-x 2");

          await term.press("ctrl+x");
          await term.press("1");
          await term.waitForTextGone("─");
          await term.waitForPlacement((ps) => ps.length === 1, "one pane after C-x 1");

          await term.press("ctrl+s");
          await term.waitForText("Find (");
          await term.press("Escape");
          await term.waitForTextGone("Find (");

          await term.press("ctrl+r");
          await term.waitForText("Find Backwards");
          await term.press("Escape");
          await term.waitForTextGone("Find Backwards");

          await term.press("ctrl+g");
          await term.waitForText("Follow Hint (");
          await term.press("Escape");
          await term.waitForTextGone("Follow Hint (");

          await term.press("alt+g");
          await term.waitForText("Follow Hint (New Buffer)");
          await term.press("Escape");
          await term.waitForTextGone("Follow Hint (New Buffer)");

          await term.press("ctrl+x");
          await term.press("b");
          await term.waitForText("Switch Buffer");
          await term.press("Escape");
          await term.waitForTextGone("Switch Buffer");

          await term.press("ctrl+x");
          await term.press("ctrl+b");
          await term.waitForText("CONTEXT");
          await term.press("q");
          await term.waitForTextGone("CONTEXT");

          await term.press("ctrl+x");
          await term.press("ctrl+c");
          expect((await term.waitForExit()).exitCode).toBe(0);
          expect(await session.waitForDaemonExit()).toBe(0);
          await expectCleanTerminalRestore(term);
        },
        { configToml: '[keymap]\nscheme = "emacs"\n' },
      );
    },
    35_000,
  );
});
