import { afterAll, beforeAll, describe, expect, test } from "bun:test";
import fs from "node:fs";
import path from "node:path";
import { startFixtureServer, type FixtureServer } from "../src/fixture-server";
import { withSunamiSession } from "../src/sunami";

let fixtures: FixtureServer;

beforeAll(() => {
  fixtures = startFixtureServer();
});

afterAll(() => {
  fixtures.close();
});

describe("sunami e2e prototype", () => {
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

        await term.press("alt+m");
        await term.waitForText("[M]");
        await term.waitFor(async () => {
          const s = await term.screen();
          return s.modes.mouseTracking && s.modes.mousePixels ? s : false;
        }, "SGR-Pixels mouse capture enabled after alt+m");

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

        const after = await term.screen();
        expect(after.modes.altScreen).toBe(false);
        expect(after.modes.mouseTracking).toBe(false);
        expect(after.modes.kittyKeyboard).toBe(0);
        expect(after.modes.cursorVisible).toBe(true);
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

        await term.press("alt+m");
        await term.waitForText("[M]");
        await term.waitFor(async () => {
          const s = await term.screen();
          return s.modes.mouseTracking && s.modes.mousePixels ? s : false;
        }, "SGR-Pixels mouse capture enabled after alt+m");

        await term.mouseWheel("down", 8, { xPx: 400, yPx: 240 });
        await term.waitForPixel(400, 240, [30, 150, 230], 20);

        await term.type("ZQ");
        const exited = await term.waitForExit();
        expect(exited.exitCode).toBe(0);

        const after = await term.screen();
        expect(after.modes.altScreen).toBe(false);
        expect(after.modes.mouseTracking).toBe(false);
        expect(after.modes.kittyKeyboard).toBe(0);
        expect(after.modes.cursorVisible).toBe(true);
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

        await term.press("alt+m");
        await term.waitForText("[M]");
        await term.waitFor(async () => {
          const s = await term.screen();
          return s.modes.mouseTracking && s.modes.mouseSgr && !s.modes.mousePixels
            ? s
            : false;
        }, "SGR-Cells mouse capture enabled after alt+m");

        await term.mouseClick({ col: 16, row: 5 });
        await term.waitForPixel(400, 240, [34, 170, 68], 20);

        await term.press("o");
        await term.waitForText("Open URL");
        await term.press("Escape");
        await term.waitForTextGone("Open URL");

        await term.type("ZQ");
        const exited = await term.waitForExit();
        expect(exited.exitCode).toBe(0);

        const after = await term.screen();
        expect(after.modes.altScreen).toBe(false);
        expect(after.modes.mouseTracking).toBe(false);
        expect(after.modes.kittyKeyboard).toBe(0);
        expect(after.modes.cursorVisible).toBe(true);
      });
    },
    30_000,
  );
});
