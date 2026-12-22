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

async function runCommand(term: TerminalHarness, cmd: string): Promise<void> {
  await term.press(":");
  await term.waitForText("Execute Command");
  await term.type(cmd);
  await term.press("Enter");
  await term.waitForTextGone("Execute Command");
}

async function expectCleanTerminalRestore(term: TerminalHarness): Promise<void> {
  const after = await term.screen();
  expect(after.modes.altScreen).toBe(false);
  expect(after.modes.mouseTracking).toBe(false);
  expect(after.modes.kittyKeyboard).toBe(0);
  expect(after.modes.cursorVisible).toBe(true);
}

describe("command coverage and input edge cases E2E", () => {
  test(
    "history-all-query cross-branch jump, p paste-url, ? find-prev, R reload-no-cache, CLI toggle-mode, and g D DevTools",
    async () => {
      await withSunamiSession(
        "input-commands-coverage",
        async (session) => {
          const term = await session.open(fixtures.url("/page-a"), {
            profile: "ghostty",
            cols: 120,
            rows: 26,
          });
          await term.waitForText("PageAlpha", 15_000);
          await term.waitForPixel(400, 240, [204, 51, 51], 20, 15_000);

          // Create two branches: /page-a -> /page-b, back to /page-a -> /page-c.
          await term.press("o");
          await term.waitForText("Open URL");
          await term.type(fixtures.url("/page-b"));
          await term.press("Enter");
          await term.waitForTextGone("Open URL");
          await term.waitForText("PageBeta");

          await term.press("H");
          await term.waitForText("PageAlpha");

          await term.press("o");
          await term.waitForText("Open URL");
          await term.type(fixtures.url("/page-c"));
          await term.press("Enter");
          await term.waitForTextGone("Open URL");
          await term.waitForText("PageGamma");

          // Cross-branch jump back onto /page-b via :history-all-query.
          await runCommand(term, "history-all-query");
          await term.waitForText("Buffer History");
          await term.type("PageBeta");
          await term.press("Enter");
          await term.waitForTextGone("Buffer History");
          await term.waitForText("PageBeta");

          // yu copies /page-b, navigate to /page-a, then p pastes into the current buffer.
          await term.type("yu");
          await term.waitForText("Copied:");
          await term.press("o");
          await term.waitForText("Open URL");
          await term.type(fixtures.url("/page-a"));
          await term.press("Enter");
          await term.waitForTextGone("Open URL");
          await term.waitForText("PageAlpha");

          await term.press("p");
          await term.waitForText("PageBeta");
          expect((await session.daemonStatus()).buffers).toBe(1);

          // ? opens "Find Backwards" prompt and matches text on /long-page.
          await term.press("o");
          await term.waitForText("Open URL");
          await term.type(fixtures.url("/long-page"));
          await term.press("Enter");
          await term.waitForTextGone("Open URL");
          await term.waitForText("pos:0,0");

          await term.press("?");
          await term.waitForText("Find Backwards");
          await term.type("needle");
          await term.press("Enter");
          await term.waitForTextGone("Find Backwards");
          await term.waitForText(/Find: \d+\/3/);

          // Cancel active find session so Chromium stops emitting FindResult on later navigations.
          await term.press("/");
          await term.waitForText("Find");
          await term.press("Escape");
          await term.waitForTextGone("Find");

          // R triggers reloadIgnoringCache() sending Pragma/Cache-Control no-cache even for public max-age=3600.
          await term.press("o");
          await term.waitForText("Open URL");
          await term.type(fixtures.url("/nocache"));
          await term.press("Enter");
          await term.waitForTextGone("Open URL");
          const initialSnap = await term.waitForText(/nocache:(\d+):bypass=false/);
          const hitNum = Number(initialSnap.text.match(/nocache:(\d+):bypass=false/)![1]);

          await term.press("R");
          await term.waitForText(`nocache:${hitNum + 1}:bypass=true`);

          // CLI cmd toggle-mode dark-mode toggles on and off cleanly.
          const onRes = await session.runCli(["cmd", "toggle-mode", "dark-mode"]);
          expect(onRes.exitCode).toBe(0);
          await term.waitForText(/\[[^\]]*\bdrk\b[^\]]*\]/);
          const offRes = await session.runCli(["cmd", "toggle-mode", "dark-mode"]);
          expect(offRes.exitCode).toBe(0);
          await term.waitForTextGone("drk");

          // g D toggles DevTools split pane open and closed.
          await term.type("gD");
          await term.waitFor(async () => {
            const st = await session.daemonStatus();
            const ps = await term.placements();
            return st.buffers === 2 && ps.length >= 2 ? st : false;
          }, "DevTools split opened");

          // Chromium can restore Console with its editor focused.
          await term.press("Escape");
          await term.type("gD");
          await term.waitFor(async () => {
            const st = await session.daemonStatus();
            const ps = await term.placements();
            return st.buffers === 1 && ps.length === 1 ? st : false;
          }, "DevTools split closed");

          await term.type("ZQ");
          expect((await term.waitForExit()).exitCode).toBe(0);
          expect(await session.waitForDaemonExit()).toBe(0);
          await expectCleanTerminalRestore(term);
        },
        { env: { SUNAMI_MEMORY_CLIPBOARD: "1" } },
      );
    },
    35_000,
  );

  test(
    "Kitty Ctrl+I vs Tab disambiguation and Insert-mode Cmd+A/C/V/Z forwarding",
    async () => {
      await withSunamiSession(
        "input-kitty-ctrl-i-tab-cmd",
        async (session) => {
          const term = await session.open(fixtures.url("/input-edge"), {
            profile: "ghostty",
            cols: 120,
            rows: 25,
          });
          await term.waitForText("InputEdge", 15_000);
          await term.waitForPixel(400, 240, [242, 242, 242], 20, 15_000);

          // In NORMAL mode with Kitty protocol active, ctrl+i toggles dark-mode (not Tab) and Tab opens *Buffers*.
          await term.press("ctrl+i");
          const afterCtrlI = await term.waitForText(/\[[^\]]*\bdrk\b[^\]]*\]/);
          expect(afterCtrlI.text).not.toContain("ID    STATE");
          await term.press("ctrl+i");
          await term.waitForTextGone("drk");

          await term.press("Tab");
          const afterTab = await term.waitForText("ID    STATE");
          expect(afterTab.text).not.toMatch(/\[[^\]]*\bdrk\b[^\]]*\]/);
          await term.press("q");
          await term.waitForTextGone("ID    STATE");
          await term.waitForText("InputEdge");

          // Focus #edge-input and verify Cmd+A/C/V/Z forward with metaKey in INSERT mode.
          await term.waitForMouseCapture();
          await term.mouseClick({ xPx: 100, yPx: 38 });
          await term.waitForText("INSERT");
          await term.waitForText("focus:in");

          await term.press("cmd+a");
          await term.press("cmd+c");
          await term.press("cmd+v");
          await term.press("cmd+z");
          await term.waitForText("meta:a,c,v,z:active=edge-input");

          await term.press("Escape");
          await term.waitForText("NORMAL");

          await term.type("ZQ");
          expect((await term.waitForExit()).exitCode).toBe(0);
          expect(await session.waitForDaemonExit()).toBe(0);
          await expectCleanTerminalRestore(term);
        },
        {
          configToml: [
            "[keymap.normal]",
            '"C-i" = "toggle-dark-mode"',
            '"Tab" = "list-buffers"',
            "",
          ].join("\n"),
        },
      );
    },
    30_000,
  );

  test(
    "keymap.auto_insert_on_editable = false and keymap.escape_blurs_input = false",
    async () => {
      await withSunamiSession(
        "input-keymap-flags",
        async (session) => {
          const term = await session.open(fixtures.url("/input-edge"), {
            profile: "ghostty",
            cols: 120,
            rows: 25,
          });
          await term.waitForText("InputEdge", 15_000);
          await term.waitForPixel(400, 240, [242, 242, 242], 20, 15_000);

          await term.waitForMouseCapture();
          await term.mouseClick({ xPx: 100, yPx: 38 });
          await term.waitForText("focus:in");

          await Bun.sleep(200);
          const stillNormal = await term.screen();
          expect(stillNormal.text).toContain("NORMAL");
          expect(stillNormal.text).not.toContain("INSERT");

          await term.press("i");
          await term.waitForText("INSERT");

          await term.press("Escape");
          await term.waitForText("NORMAL");
          await Bun.sleep(200);
          const afterEsc = await term.screen();
          expect(afterEsc.text).toContain("focus:in");
          expect(afterEsc.text).not.toContain("focus:out");

          // Input remains focused across Escape, so pressing `i` and typing modifies #edge-input immediately.
          await term.press("i");
          await term.waitForText("INSERT");
          await term.type("Z");
          await term.waitForText(/val:.*Z/);

          await term.press("Escape");
          await term.waitForText("NORMAL");

          await term.type("ZQ");
          expect((await term.waitForExit()).exitCode).toBe(0);
          expect(await session.waitForDaemonExit()).toBe(0);
          await expectCleanTerminalRestore(term);
        },
        {
          configToml: [
            "[keymap]",
            "auto_insert_on_editable = false",
            "escape_blurs_input = false",
            "",
          ].join("\n"),
        },
      );
    },
    30_000,
  );
});

test("DevTools follows only fresh terminal backgrounds on each open", async () => {
  await withSunamiSession("inspector-appearance", async session => {
    const term = await session.open(fixtures.url("/page-a#watch-theme"), {
      rows: 41, cols: 110,
      profile: { xtversion: "ghostty 1.3.1", backgroundReplies: [
        null, { value: "rgb:0/0/0" }, { value: "rgb:ffff/ffff/ffff" },
        { value: "malformed" }, { value: "rgb:0/0/0", delayMs: 400 },
        { value: "rgb:f/f/f", delayMs: 400 },
      ] },
    });
    await term.waitForText("PageAlpha");
    async function sample() {
      await term.press("F12");
      await term.waitForText("DevTools");
      await term.waitForPlacement(ps => ps.some(p => p.viewportRow > 0 && p.pixelWidth === 1100), "inspector");
      // Wait through both the 250 ms probe deadline and the delayed replies.
      await Bun.sleep(700);
      const pixel = await term.pixelAt(400, 745);
      expect(pixel).not.toBeNull();
      await term.press("F12");
      await term.waitForText("PageAlpha");
      await term.waitForTextGone("─");
      return pixel!.r < 128;
    }
    const system = await sample();
    expect(await sample()).toBe(true);
    expect(await sample()).toBe(false);
    expect(await sample()).toBe(system);
    expect(await sample()).toBe(system);
    expect(await sample()).toBe(system);
    await term.type("ZQ");
    expect((await term.waitForExit()).exitCode).toBe(0);
  });
}, 30_000);
