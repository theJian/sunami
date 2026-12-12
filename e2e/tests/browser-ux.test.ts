import { afterAll, beforeAll, describe, expect, test } from "bun:test";
import fs from "node:fs";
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

async function enableMouseCapture(
  term: TerminalHarness,
  expectPixels: boolean,
): Promise<void> {
  await term.press("alt+m");
  await term.waitForText("[M]");
  await term.waitFor(async () => {
    const s = await term.screen();
    if (!s.modes.mouseTracking) return false;
    return expectPixels ? s.modes.mousePixels : s.modes.mouseSgr && !s.modes.mousePixels;
  }, expectPixels ? "SGR-Pixels mouse capture enabled after alt+m" : "SGR-Cells mouse capture enabled after alt+m");
}

async function expectCleanTerminalRestore(term: TerminalHarness): Promise<void> {
  const after = await term.screen();
  expect(after.modes.altScreen).toBe(false);
  expect(after.modes.mouseTracking).toBe(false);
  expect(after.modes.kittyKeyboard).toBe(0);
  expect(after.modes.cursorVisible).toBe(true);
}

describe("sunami browser UX E2E", () => {
  test(
    "ghostty: mouse click on button, prompt crop, Kitty Escape, split pane, and clean teardown",
    async () => {
      await withSunamiSession("ghostty-click-crop-split", async (session) => {
        const term = await session.open(fixtures.url("/interactive"), {
          profile: "ghostty",
          cols: 80,
          rows: 25,
          cellW: 10,
          cellH: 20,
        });

        await term.waitForPixel(400, 240, [230, 50, 30], 20, 15_000);
        await term.waitForPixel(160, 100, [30, 100, 230], 20);

        const initial = await term.screen();
        expect(initial.modes.kittyKeyboard).toBeGreaterThan(0);
        expect(initial.modes.mouseTracking).toBe(false);

        await enableMouseCapture(term, true);

        await term.mouseClick({ xPx: 160, yPx: 100 });
        await term.waitForPixel(400, 240, [34, 170, 68], 20);

        await term.press("o");
        await term.waitForText("Open URL");
        const promptPlacements = await term.waitForPlacement(
          (ps) => ps.some((p) => p.sourceHeight > 0 && p.sourceHeight < 480),
          "cropped placement while prompt buffer open",
        );
        expect(promptPlacements[0].sourceHeight).toBeLessThan(480);

        const dumpDir = path.join(session.tempDir, "artifact-check");
        const dumped = await term.dumpArtifacts(dumpDir);
        expect(fs.existsSync(dumped.screenFile)).toBe(true);
        expect(fs.existsSync(dumped.placementsFile)).toBe(true);
        expect(dumped.pngFiles.length).toBeGreaterThan(0);
        const pngHeader = fs.readFileSync(dumped.pngFiles[0]).subarray(0, 4);
        expect([...pngHeader]).toEqual([0x89, 0x50, 0x4e, 0x47]);

        await term.press("Escape");
        await term.waitForPlacement(
          (ps) => ps.some((p) => p.sourceHeight === 480),
          "restored 480px placement after Escape",
        );

        await term.press("ctrl+w");
        await term.press("v");
        await term.waitForText("│");
        await term.waitForPlacement(
          (ps) => ps.length >= 2,
          "two placements after vertical split",
        );

        await term.type("ZQ");
        const exited = await term.waitForExit();
        expect(exited.exitCode).toBe(0);
        expect(await session.waitForDaemonExit()).toBe(0);

        await expectCleanTerminalRestore(term);
      });
    },
    30_000,
  );

  test(
    "ghostty: mouse wheel scrolling updates rendered page pixels",
    async () => {
      await withSunamiSession("ghostty-wheel-scroll", async (session) => {
        const term = await session.open(fixtures.url("/scroll"), {
          profile: "ghostty",
          cols: 80,
          rows: 25,
          cellW: 10,
          cellH: 20,
        });

        await term.waitForPixel(400, 240, [230, 50, 30], 20, 15_000);

        await enableMouseCapture(term, true);

        await term.mouseWheel("down", 8, { xPx: 400, yPx: 240 });
        await term.waitForPixel(400, 240, [30, 150, 230], 20);

        await term.type("ZQ");
        const exited = await term.waitForExit();
        expect(exited.exitCode).toBe(0);
        expect(await session.waitForDaemonExit()).toBe(0);

        await expectCleanTerminalRestore(term);
      });
    },
    30_000,
  );

  test(
    "wezterm fallback: inline zlib Kitty graphics, SGR-Cells mouse click, legacy Escape",
    async () => {
      await withSunamiSession("wezterm-fallback", async (session) => {
        const term = await session.open(fixtures.url("/interactive"), {
          profile: "wezterm",
          cols: 80,
          rows: 25,
          cellW: 10,
          cellH: 20,
        });

        await term.waitForPixel(400, 240, [230, 50, 30], 20, 15_000);

        const initial = await term.screen();
        expect(initial.modes.kittyKeyboard).toBe(0);
        expect(initial.modes.mouseTracking).toBe(false);
        expect(initial.modes.mousePixels).toBe(false);

        await enableMouseCapture(term, false);

        await term.mouseClick({ col: 16, row: 5 });
        await term.waitForPixel(400, 240, [34, 170, 68], 20);

        await term.press("o");
        await term.waitForText("Open URL");
        await term.press("Escape");
        await term.waitForTextGone("Open URL");

        await term.type("ZQ");
        const exited = await term.waitForExit();
        expect(exited.exitCode).toBe(0);
        expect(await session.waitForDaemonExit()).toBe(0);

        await expectCleanTerminalRestore(term);
      });
    },
    30_000,
  );

  test(
    "ghostty: History Tree buffer deletes image placement and q restores WebBuffer",
    async () => {
      await withSunamiSession("ghostty-history-tree", async (session) => {
        const term = await session.open(fixtures.url("/interactive"), {
          profile: "ghostty",
          cols: 80,
          rows: 25,
          cellW: 10,
          cellH: 20,
        });

        await term.waitForPixel(400, 240, [230, 50, 30], 20, 15_000);

        await term.type("gt");
        await term.waitForText("History Tree");
        await term.waitForPlacement(
          (ps) => ps.length === 0,
          "image deleted while History Tree open",
        );

        await term.press("q");
        await term.waitForTextGone("History Tree");
        await term.waitForText("NORMAL");
        await term.waitForPlacement(
          (ps) => ps.some((p) => p.pixelWidth === 800 && p.pixelHeight === 480),
          "restored 800x480 placement after leaving History Tree",
        );
        await term.waitForPixel(400, 240, [230, 50, 30], 20);

        await term.type("ZQ");
        const exited = await term.waitForExit();
        expect(exited.exitCode).toBe(0);
        expect(await session.waitForDaemonExit()).toBe(0);

        await expectCleanTerminalRestore(term);
      });
    },
    30_000,
  );

  test(
    "ghostty: multi-client attach, engine crash recovery with identical pixels, and ZZ detach",
    async () => {
      await withSunamiSession("ghostty-multiclient-recovery", async (session) => {
        const term1 = await session.open(fixtures.url("/interactive"), {
          profile: "ghostty",
          cols: 80,
          rows: 25,
          cellW: 10,
          cellH: 20,
        });
        await term1.waitForPixel(400, 240, [230, 50, 30], 20, 15_000);
        await term1.waitForPixel(160, 100, [30, 100, 230], 20);

        const term2 = await session.open("", {
          profile: "ghostty",
          cols: 80,
          rows: 25,
          cellW: 10,
          cellH: 20,
        });
        await term2.waitForPlacement(
          (ps) => ps.some((p) => p.pixelWidth === 800 && p.pixelHeight === 480),
          "second client receives 800x480 placement",
          12_000,
        );
        await term2.waitForPixel(400, 240, [230, 50, 30], 20, 15_000);
        await term2.waitForPixel(160, 100, [30, 100, 230], 20);

        const gen1 = Math.max(
          0,
          ...(await term1.placements())
            .filter((p) => p.pixelWidth === 800 && p.pixelHeight === 480)
            .map((p) => p.generation),
        );
        const gen2 = Math.max(
          0,
          ...(await term2.placements())
            .filter((p) => p.pixelWidth === 800 && p.pixelHeight === 480)
            .map((p) => p.generation),
        );

        const status = await session.daemonStatus();
        expect(status.engine_pid).toBeGreaterThan(1);

        process.kill(status.engine_pid, "SIGTERM");
        await term1.waitForText("Engine restored", 12_000);

        await term1.waitFor(
          async () => {
            const p1 = (await term1.placements()).filter(
              (p) =>
                p.pixelWidth === 800 &&
                p.pixelHeight === 480 &&
                p.generation > gen1 &&
                p.pixelHash.length === 16,
            );
            if (p1.length === 0) return false;
            const p2 = (await term2.placements()).filter(
              (p) =>
                p.pixelWidth === 800 &&
                p.pixelHeight === 480 &&
                p.generation > gen2 &&
                p.pixelHash === p1[0].pixelHash,
            );
            return p2.length > 0 ? { a: p1[0], b: p2[0] } : false;
          },
          "both viewers receive fresh 800x480 frames with identical pixelHash",
          12_000,
        );

        await term1.waitForPixel(400, 240, [230, 50, 30], 20);
        await term1.waitForPixel(160, 100, [30, 100, 230], 20);
        await term2.waitForPixel(400, 240, [230, 50, 30], 20);
        await term2.waitForPixel(160, 100, [30, 100, 230], 20);

        await term2.type("ZZ");
        const exited2 = await term2.waitForExit();
        expect(exited2.exitCode).toBe(0);
        await expectCleanTerminalRestore(term2);

        expect((await term1.status()).alive).toBe(true);

        await term1.type("ZQ");
        const exited1 = await term1.waitForExit();
        expect(exited1.exitCode).toBe(0);
        expect(await session.waitForDaemonExit()).toBe(0);
        await expectCleanTerminalRestore(term1);
      });
    },
    30_000,
  );
});
