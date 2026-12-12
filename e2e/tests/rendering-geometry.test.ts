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

describe("viewport rendering geometry and HiDPI E2E", () => {
  test(
    "live SIGWINCH resize on single-pane and split-pane layouts updates geometry without overlap",
    async () => {
      await withSunamiSession("sigwinch-resize-split", async (session) => {
        const term = await session.open(fixtures.url("/page-a"), {
          profile: "ghostty",
          cols: 80,
          rows: 25,
          cellW: 10,
          cellH: 20,
        });

        await term.waitForPlacement(
          (ps) => ps.some((p) => p.pixelWidth === 800 && p.pixelHeight === 480),
          "initial 800x480 placement",
          15_000,
        );
        await term.waitForPixel(400, 240, [204, 51, 51], 20, 15_000);

        await term.resize(100, 30);
        await term.waitForPlacement(
          (ps) => ps.some((p) => p.pixelWidth === 1000 && p.pixelHeight === 580),
          "resized 1000x580 placement after SIGWINCH",
          12_000,
        );
        await term.waitForPixel(900, 500, [204, 51, 51], 20);

        await term.press("ctrl+w");
        await term.press("v");
        await term.waitForText("│");

        await term.press("O");
        await term.waitForText("Open URL (New Buffer)");
        await term.type(fixtures.url("/page-b"));
        await term.press("Enter");
        await term.waitForText("PageBeta");
        await term.waitForPixel(200, 240, [204, 51, 51], 20);
        await term.waitForPixel(750, 240, [34, 136, 51], 20);

        await term.resize(120, 34);
        const splitResized = await term.waitForPlacement((ps) => {
          if (ps.length < 2) return false;
          const totalW = ps.reduce((acc, p) => acc + p.pixelWidth, 0);
          return totalW >= 1150 && ps.every((p) => p.pixelHeight === 660);
        }, "split placements resized cleanly for 120x34 viewport");

        const sorted = [...splitResized].sort((a, b) => a.viewportCol - b.viewportCol);
        expect(sorted.length).toBeGreaterThanOrEqual(2);
        expect(sorted[0].viewportCol + sorted[0].gridCols).toBeLessThanOrEqual(
          sorted[1].viewportCol,
        );
        expect(sorted[0].viewportRow + sorted[0].gridRows).toBe(33);
        expect(sorted[1].viewportRow + sorted[1].gridRows).toBe(33);

        await term.waitForPixel(200, 300, [204, 51, 51], 20);
        await term.waitForPixel(950, 300, [34, 136, 51], 20);

        await term.type("ZQ");
        expect((await term.waitForExit()).exitCode).toBe(0);
        expect(await session.waitForDaemonExit()).toBe(0);
        await expectCleanTerminalRestore(term);
      });
    },
    35_000,
  );

  for (const profile of ["ghostty", "kitty"] as const) {
    test(
      `${profile}: dirty-rect partial patch survives prompt crop/restore with zero DOM reflow`,
      async () => {
        await withSunamiSession(`dirty-rect-no-reflow-${profile}`, async (session) => {
          const term = await session.open(fixtures.url("/partial-reflow"), {
            profile,
            cols: 80,
            rows: 25,
            cellW: 10,
            cellH: 20,
          });

          await term.waitForText("geom:480:0", 15_000);
          await term.waitForPixel(400, 240, [230, 50, 30], 20, 15_000);
          await term.waitForPixel(80, 80, [30, 100, 230], 20, 15_000);

          await enableMouseCapture(term);
          await term.mouseClick({ xPx: 80, yPx: 80 });

          await term.waitForPixel(80, 80, [34, 170, 68], 20);
          await term.waitForPixel(400, 240, [230, 50, 30], 20);

          await term.press("o");
          await term.waitForText("Open URL");
          await term.waitForPlacement(
            (ps) => ps.some((p) => p.z === 0 && p.sourceHeight > 0 && p.sourceHeight < 480),
            "cropped base placement while prompt buffer open",
          );
          await term.waitForPixel(80, 80, [34, 170, 68], 20);

          await term.press("Escape");
          await term.waitForTextGone("Open URL");
          await term.waitForPlacement(
            (ps) => ps.some((p) => p.z === 0 && p.sourceHeight === 480),
            "restored 480px base placement after Escape",
          );

          await term.waitForPixel(80, 80, [34, 170, 68], 20);
          await term.waitForPixel(400, 240, [230, 50, 30], 20);

          const snap = await term.screen();
          expect(snap.text).toContain("geom:480:0");

          await term.type("ZQ");
          expect((await term.waitForExit()).exitCode).toBe(0);
          expect(await session.waitForDaemonExit()).toBe(0);
          await expectCleanTerminalRestore(term);
        });
      },
      30_000,
    );
  }

  test(
    "CPU NativeImage OSR fallback (general.gpu_osr = false): render, click, and wheel scroll",
    async () => {
      await withSunamiSession(
        "cpu-osr-fallback",
        async (session) => {
          const term = await session.open(fixtures.url("/interactive"), {
            profile: "ghostty",
            cols: 80,
            rows: 25,
            cellW: 10,
            cellH: 20,
          });

          await term.waitForPixel(400, 240, [230, 50, 30], 20, 15_000);
          await term.waitForPixel(160, 100, [30, 100, 230], 20, 15_000);

          await enableMouseCapture(term);
          await term.mouseClick({ xPx: 160, yPx: 100 });
          await term.waitForPixel(400, 240, [34, 170, 68], 20);

          await term.press("o");
          await term.waitForText("Open URL");
          await term.type(fixtures.url("/scroll"));
          await term.press("Enter");
          await term.waitForText("scroll:0");
          await term.waitForPixel(400, 240, [230, 50, 30], 20);

          await term.mouseWheel("down", 8, { xPx: 400, yPx: 240 });
          await term.waitForPixel(400, 240, [30, 150, 230], 20);

          await term.type("ZQ");
          expect((await term.waitForExit()).exitCode).toBe(0);
          expect(await session.waitForDaemonExit()).toBe(0);
          await expectCleanTerminalRestore(term);
        },
        { configToml: "[general]\ngpu_osr = false\n" },
      );
    },
    30_000,
  );

  test(
    "Retina HiDPI scaling (SUNAMI_DPR=2): renders 2x pixels and maps physical clicks via 1/dpr",
    async () => {
      await withSunamiSession("retina-dpr-2", async (session) => {
        const term = await session.open(fixtures.url("/dpr-target"), {
          profile: "ghostty",
          cols: 80,
          rows: 25,
          cellW: 20,
          cellH: 40,
          env: { SUNAMI_DPR: "2" },
        });

        await term.waitForPlacement(
          (ps) => ps.some((p) => p.pixelWidth === 1600 && p.pixelHeight === 960),
          "2x physical 1600x960 placement",
          15_000,
        );
        await term.waitForPixel(200, 200, [230, 50, 30], 20, 15_000);
        await term.waitForPixel(440, 230, [230, 50, 30], 20, 15_000);
        await term.waitForPixel(880, 460, [30, 100, 230], 20, 15_000);

        await enableMouseCapture(term);

        await term.mouseClick({ xPx: 440, yPx: 230 });
        await term.waitForText("dpr:miss:");
        await term.waitForPixel(200, 200, [230, 50, 30], 20);

        await term.mouseClick({ xPx: 880, yPx: 460 });
        await term.waitForText("dpr:hit");
        await term.waitForPixel(200, 200, [34, 170, 68], 20);

        await term.type("ZQ");
        expect((await term.waitForExit()).exitCode).toBe(0);
        expect(await session.waitForDaemonExit()).toBe(0);
        await expectCleanTerminalRestore(term);
      });
    },
    30_000,
  );
});
