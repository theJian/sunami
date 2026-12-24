import { afterAll, beforeAll, describe, expect, test } from "bun:test";
import { startFixtureServer, type FixtureServer } from "../src/fixture-server";
import { withSunamiSession } from "../src/sunami";

let fixtures: FixtureServer;

beforeAll(() => { fixtures = startFixtureServer(); });
afterAll(() => { fixtures.close(); });

describe("terminal mouse input", () => {
  for (const [page, x, y] of [["mouse-select", 0, 0], ["mouse-select-frame", 100, 60]] as const) {
    test(`clicking a select opens its picker and chooses an option on ${page}`, async () => {
      await withSunamiSession(page, async session => {
        const term = await session.open(fixtures.url("/" + page));
        await term.waitForPixel(x + 250, y + 100, [204, 51, 51], 20);
        await term.mouseClick({ xPx: x + 80, yPx: y + 30 });
        await term.waitForPixel(x + 130, y + 110, [51, 102, 204], 20);
        await term.mouseClick({ xPx: x + 80, yPx: y + 110 });
        await term.waitForPixel(x + 250, y + 100, [34, 170, 68], 20);
      });
    }, 30_000);
  }

  test("a cross-site popup repaints after scrolling", async () => {
    await withSunamiSession("popup-scroll", async session => {
      const term = await session.open(fixtures.url("/scroll-link"));
      await term.waitForText("ScrollLink");
      await term.waitForPixel(400, 200, [255, 255, 255], 20);
      await term.mouseClick({ xPx: 40, yPx: 30 });
      await term.waitForText("scroll:0");
      await term.waitForPixel(400, 400, [230, 50, 30], 20);
      await term.type("jjjj");
      await term.waitForText("scroll:360");
      await term.waitForPixel(400, 400, [30, 150, 230], 20);
      await term.mouseWheel("up", 6, { xPx: 400, yPx: 400 });
      await term.waitForText("scroll:120");
      await term.waitForPixel(400, 400, [230, 50, 30], 20);
    });
  }, 30_000);

  test("clicks toggle a cross-site checkbox and still reach the parent", async () => {
    await withSunamiSession("mouse-frame", async session => {
      const term = await session.open(fixtures.url("/mouse-frame"));
      await term.waitForText("MouseFrame");
      await term.waitForPixel(300, 120, [204, 51, 51], 20);
      await term.mouseClick({ xPx: 222, yPx: 122 });
      await term.waitForPixel(300, 120, [34, 170, 68], 20);
      await term.mouseClick({ xPx: 50, yPx: 30 });
      await term.waitForText("ParentClicked");
    });
  }, 30_000);

  test("Ghostty tracks links, text and blank space across prompts and buffer switches", async () => {
    await withSunamiSession("mouse-cursor", async session => {
      const term = await session.open([fixtures.url("/page-a"), fixtures.url("/mouse")], {
        profile: "ghostty", cellW: 20, cellH: 40, env: { SUNAMI_DPR: "2" },
      });
      const expectShape = (shape: string) =>
        term.waitFor(async () => (await term.screen()).modes.pointerShape === shape, `cursor ${shape}`);
      const move = (x: number, y: number) => term.mouse("move", { xPx: 2 * x, yPx: 2 * y });

      await term.waitForText("PageAlpha");
      await term.waitForPixel(800, 480, [204, 51, 51], 20);
      await move(42, 28);
      await expectShape("pointer");
      const writes = (await term.screen()).modes.pointerWrites;
      for (let x = 43; x < 60; x++) await move(x, 28);
      await move(42, 58);
      await move(280, 90);
      await expectShape("default");
      expect((await term.screen()).modes.pointerWrites).toBe(writes + 1);
      await move(42, 28);
      await expectShape("pointer");
      await term.press("o");
      const prompt = await term.waitForText("Open URL");
      await expectShape("default");
      const row = prompt.text.split("\n").findIndex(line => line.includes("Open URL"));
      await move(72, row * 20 + 10);
      await expectShape("text");
      await move(72, row * 20 + 30);
      await expectShape("pointer");
      await term.press("Escape");
      await term.waitForTextGone("Open URL");
      await expectShape("default");
      await move(43, 28);
      await expectShape("pointer");
      await move(180, 45);
      await expectShape("default");

      // The same stationary point is a pointer target on the next page.
      await term.type("]b");
      await term.waitForText("MouseReady");
      await expectShape("pointer");
      await move(90, 110);
      await expectShape("text");
      await move(360, 265);
      await expectShape("default");
      await move(180, 45);
      await expectShape("pointer");
      await term.mouseWheel("down", 3, { xPx: 360, yPx: 90 });
      await term.waitForText("Offset:0,120");
      await expectShape("default");
      await term.mouseWheel("up", 3, { xPx: 360, yPx: 90 });
      await term.waitForText("Offset:0,0");
      await expectShape("pointer");
      await term.type("[b");
      await term.waitForText("PageAlpha");
      await expectShape("default");
    });
  }, 30_000);

  test("hover, selection by drag, double and triple clicks, and page context menus", async () => {
    await withSunamiSession("mouse-selection", async session => {
      const term = await session.open(fixtures.url("/mouse"));
      await term.waitForText("MouseReady");
      await term.waitForPixel(80, 45, [204, 51, 51], 20);
      await term.mouse("move", { xPx: 80, yPx: 45 });
      await term.waitForPixel(80, 45, [34, 136, 51], 20);
      await term.waitFor(async () => (await term.screen()).modes.pointerShape === "pointer", "link pointer");
      await term.mouse("move", { xPx: 80, yPx: 490 });
      await term.waitForPixel(80, 45, [204, 51, 51], 20);
      expect((await term.screen()).modes.pointerShape).toBe("default");

      await term.type("yy");
      await term.waitForText("No text selected");
      expect(await term.osc52()).toEqual([]);

      const start = { xPx: 2, yPx: 110 };
      const end = { xPx: 145, yPx: 110 };
      await term.mouse("down", start);
      await term.mouse("move", end, "left");
      await term.waitForText("Dragging");
      await term.mouse("up", end);
      await term.waitForText("Up1:0:drag:alpha beta");

      await term.type("yy");
      await term.waitForText("Copied: alpha beta");
      expect((await term.osc52()).at(-1)?.trim()).toBe("alpha beta");

      const word = { xPx: 104, yPx: 110 };
      await term.mouseClick(word);
      await term.mouseClick(word);
      await term.waitForText("Up2:0:beta");
      await term.mouseClick(word);
      await term.waitForText("Up3:0:alpha beta gamma");
      await term.mouseClick(word, "right");
      await term.waitForText("Copy selection");
      await term.press("Enter");
      await term.waitForText("Copied to clipboard");
      expect((await term.osc52()).at(-1)?.trim()).toBe("alpha beta gamma");
      await term.mouseClick({ xPx: 70, yPx: 45 }, "right");
      await term.waitForText("SiteMenu");
      expect((await term.screen()).text).not.toContain("Page menu");
    }, { configToml: "[clipboard]\nosc52 = true\n" });
  }, 30_000);

  test("dragging across a split releases on the original page, hover and wheel preserve focus", async () => {
    await withSunamiSession("mouse-split", async session => {
      const term = await session.open(fixtures.url("/mouse"));
      await term.waitForText("MouseReady");
      await term.press("ctrl+w");
      await term.press("v");
      await term.waitForText("│");
      await term.press("O");
      await term.waitForText("Open URL (New Buffer)");
      await term.type(fixtures.url("/page-a"));
      await term.press("Enter");
      await term.waitForText("PageAlpha");
      const left = { xPx: 90, yPx: 50 };
      const right = { xPx: 620, yPx: 130 };
      await term.mouse("move", left);
      await term.waitForPixel(90, 50, [34, 136, 51], 20);
      await term.mouseWheel("down", 3, left);
      await term.waitForPixel(90, 50, [255, 255, 255], 20);
      expect((await term.screen()).text).toContain("PageAlpha");
      await term.mouse("down", left);
      await term.waitForText("Offset:0,120");
      await term.mouse("move", { xPx: 250, yPx: 55 }, "left");
      await term.waitForText("Dragging");
      await term.mouse("move", right, "left");
      await term.mouse("up", right);
      await term.waitForText("Up1:0:drag");
      await term.mouseClick(right);
      await term.waitForText("PageAlpha");
    });
  }, 30_000);

  test("click a buffer row, open the URL editor and choose a suggestion with the mouse", async () => {
    await withSunamiSession("mouse-ui", async session => {
      const term = await session.open([fixtures.url("/page-a"), fixtures.url("/page-b")]);
      await term.waitForText("PageAlpha");
      await term.press("B");
      await term.waitForText("ID    STATE");
      await term.mouseClick({ col: 10, row: 4 });
      await term.waitForText("PageBeta");
      await term.waitForTextGone("ID    STATE");
      await term.mouseClick({ col: 28, row: 24 });
      await term.waitForText("Open URL");
      await term.press("ctrl+u");
      await term.waitForText("PageAlpha");
      const row = (await term.screen()).text.split("\n").findIndex(line => line.includes("PageAlpha"));
      expect(row).toBeGreaterThan(0);
      await term.mouseClick({ col: 14, row });
      await term.waitForTextGone("Open URL");
      await term.waitForText("PageAlpha");
    });
  }, 30_000);

  test("Shift-wheel scrolls horizontally and releasing capture cancels a drag", async () => {
    await withSunamiSession("mouse-wheel", async session => {
      const term = await session.open(fixtures.url("/mouse"));
      await term.waitForText("MouseReady");
      await term.waitForPixel(80, 45, [204, 51, 51], 20);
      const pos = { xPx: 175, yPx: 50 };
      await term.mouseWheel("down", 1, pos, ["shift"]);
      await term.waitForText("Offset:40,0");
      await term.mouse("down", pos);
      await term.mouse("move", { xPx: 95, yPx: 50 }, "left");
      await term.waitForText("Dragging");
      await term.press("alt+m");
      await term.waitForText("Mouse capture disabled");
      await term.press("Escape");
      await term.waitForText("Up1:0:drag");
      expect((await term.screen()).modes.mouseTracking).toBe(false);
      expect((await term.screen()).modes.pointerShape).toBe("text");
      await term.press("alt+m");
      await term.waitForMouseCapture();
      await term.mouseClick(pos);
      await term.waitForText(/Up1:0: —/);
      await term.type("ZQ");
      expect((await term.waitForExit()).exitCode).toBe(0);
      expect((await term.screen()).modes.pointerShape).toBe("text");
    });
  }, 30_000);

  test("right-click offers browser actions on links and dismisses without clicking through", async () => {
    await withSunamiSession("mouse-menu", async session => {
      const term = await session.open(fixtures.url("/page-a"));
      await term.waitForText("PageAlpha");
      await term.waitForPixel(400, 240, [204, 51, 51], 20);
      const link = { xPx: 42, yPx: 28 };
      await term.mouseClick(link, "right");
      const menu = await term.waitForText("Copy link address");
      const row = menu.text.split("\n").findIndex(line => line.includes("Copy link address"));
      await term.mouseClick({ col: 12, row });
      await term.waitForText("Copied to clipboard");
      expect(await term.osc52()).toContain(fixtures.url("/page-b"));
      await term.mouseClick(link, "right");
      await term.waitForText("Open link in background");
      await term.type("open");
      await term.press("Enter");
      await term.waitForText("[1/2]");
      await term.mouseClick({ xPx: 300, yPx: 120 }, "right");
      await term.waitForText("Page menu");
      await term.mouseClick(link);
      await term.waitForTextGone("Page menu");
      expect((await term.screen()).text).toContain("PageAlpha");
    }, { configToml: "[clipboard]\nosc52 = true\n" });
  }, 30_000);

  test("middle-click opens a link in a background buffer", async () => {
    await withSunamiSession("mouse-background", async session => {
      const term = await session.open(fixtures.url("/page-a"));
      await term.waitForText("PageAlpha");
      await term.waitForPixel(400, 240, [204, 51, 51], 20);
      await term.mouseClick({ xPx: 42, yPx: 28 }, "middle");
      await term.waitForText("[1/2]");
      expect((await term.screen()).text).toContain("PageAlpha");
      await term.type("]b");
      await term.waitForText("PageBeta");
    });
  }, 30_000);
});
