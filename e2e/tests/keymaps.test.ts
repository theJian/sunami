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

async function runPromptCommand(term: TerminalHarness, cmd: string): Promise<void> {
  await term.press(":");
  await term.waitForText("Execute Command");
  await term.type(cmd);
  await term.press("Enter");
}

describe("sunami keymaps E2E", () => {
  test(
    "vi scrolling works while an image is still loading",
    async () => {
      await withSunamiSession("keymaps-loading", async (session) => {
        const term = await session.open(fixtures.url("/loading-page"), { profile: "ghostty" });
        await term.waitForText("pos:0,0", 15_000);
        await term.waitForPixel(400, 240, [230, 50, 30], 20, 15_000);
        await term.press("j");
        await term.waitForText(/pos:0,[1-9]\d*/);
        await term.press("G");
        await term.waitForPixel(400, 240, [30, 100, 230], 20);
        await term.type("gg");
        await term.waitForText(/⟳\d+% pos:0,0/);
        await quitCleanly(term, () => session.waitForDaemonExit());
      });
    },
    30_000,
  );

  test(
    "vi normal scrolling (j/k/h/l, C-d/C-u, G, gg) updates scroll title and pixels",
    async () => {
      await withSunamiSession("keymaps-vi-scroll", async (session) => {
        const term = await session.open(fixtures.url("/long-page"), { profile: "ghostty" });
        await term.waitForText("pos:0,0", 15_000);
        await term.waitForPixel(400, 240, [230, 50, 30], 20, 15_000);

        await term.type("jjj");
        await term.waitForText(/pos:0,[1-9]\d*/);

        await term.type("ll");
        await term.waitForText(/pos:[1-9]\d*,/);

        await term.type("hh");
        await term.waitForText(/pos:0,/);

        await term.press("ctrl+d");
        await term.press("ctrl+d");
        await term.waitForPixel(400, 240, [34, 170, 68], 20);

        await term.press("ctrl+u");
        await term.press("ctrl+u");
        await term.waitForPixel(400, 240, [230, 50, 30], 20);

        await term.press("G");
        await term.waitForPixel(400, 240, [30, 100, 230], 20);

        await term.type("gg");
        await term.waitForText("pos:0,0");
        await term.waitForPixel(400, 240, [230, 50, 30], 20);

        await quitCleanly(term, () => session.waitForDaemonExit());
      });
    },
    30_000,
  );

  test(
    "vi modes: editable auto-insert, CJK paste, Insert Escape blur, and Passthrough exit (C-S-Esc & WezTerm M-Esc)",
    async () => {
      await withSunamiSession("keymaps-vi-modes", async (session) => {
        const term = await session.open(fixtures.url("/forms"), { profile: "ghostty" });
        await term.waitForText("Forms", 15_000);
        await term.waitForPixel(500, 240, [242, 242, 242], 20, 15_000);

        // Mouse click on <input id="txt"> triggers editable auto-insert.
        await term.press("alt+m");
        await term.waitForText("[M]");
        await term.mouseClick({ xPx: 160, yPx: 46 });
        await term.waitForText("INSERT");

        await term.type("hello");
        await term.paste("你好世界");
        await term.waitForText("val:hello你好世界");

        await term.press("Escape");
        await term.waitForText("NORMAL");

        // Manual insert mode entry/exit.
        await term.press("i");
        await term.waitForText("INSERT");
        await term.press("Escape");
        await term.waitForText("NORMAL");

        // Passthrough forwards Escape to the page and exits on C-S-Esc.
        await term.press("ctrl+z");
        await term.waitForText("PASSTHROUGH");
        await term.press("Escape");
        await term.waitForText("esc-seen");
        expect((await term.screen()).text).toContain("PASSTHROUGH");

        await term.press("ctrl+shift+Escape");
        await term.waitForText("NORMAL");

        await term.type("ZZ");
        expect((await term.waitForExit()).exitCode).toBe(0);
        await expectCleanTerminalRestore(term);

        // WezTerm fallback: legacy M-Esc (\x1b\x1b) exits Passthrough.
        const wez = await session.open(fixtures.url("/forms"), { profile: "wezterm" });
        await wez.waitForText("Forms", 15_000);
        await wez.press("ctrl+z");
        await wez.waitForText("PASSTHROUGH");
        await wez.press("Escape");
        await wez.waitForText("esc-seen");
        await wez.press("alt+Escape");
        await wez.waitForText("NORMAL");

        await quitCleanly(wez, () => session.waitForDaemonExit());
      });
    },
    30_000,
  );

  test(
    "hybrid link hinting: leading-space fuzzy filter, F background multi-mark with Shift+Tab, and yf copy",
    async () => {
      await withSunamiSession("keymaps-hybrid-hints", async (session) => {
        const term = await session.open(fixtures.url("/forms"), { profile: "ghostty" });
        await term.waitForText("Forms", 15_000);
        await term.waitForPixel(500, 240, [242, 242, 242], 20, 15_000);

        // 1. f + leading space fuzzy filter follows Open Gamma Link -> /page-c.
        await term.press("f");
        await term.waitForText("Follow Hint");
        await term.type(" gamma");
        await term.waitForText("Open Gamma Link");
        await term.press("Enter");
        await term.waitForText("PageGamma");
        await term.waitForPixel(400, 240, [34, 85, 204], 20);

        // Back to /forms.
        await term.press("H");
        await term.waitForText("Forms");

        // 2. F background hint with Tab mark + Shift+Tab unmark keeps focus on /forms.
        await term.press("F");
        await term.waitForText("Follow Hint (New Buffer)");
        await term.press("Down");
        await term.press("Down");
        await term.press("Tab"); // mark Open Beta Link
        await term.press("Tab"); // mark Open Gamma Link
        await term.press("shift+Tab"); // move up & unmark Open Gamma Link
        await term.press("Enter");

        await term.waitForText("[1/2]");
        expect((await term.screen()).text).toContain("Forms");

        await term.type("]b");
        await term.waitForText("[2/2]");
        await term.waitForText("PageBeta");
        await term.waitForPixel(400, 240, [34, 136, 51], 20);

        await term.type("[b");
        await term.waitForText("Forms");

        // 3. yf copies link URL and P pastes it into a new buffer.
        await term.type("yf");
        await term.waitForText("Copy Hint URL");
        await term.type(" gamma");
        await term.waitForText("Open Gamma Link");
        await term.press("Enter");
        await term.waitForText("Copied:");

        await term.press("P");
        await term.waitForText("[3/3]");
        await term.waitForText("PageGamma");
        await term.waitForPixel(400, 240, [34, 85, 204], 20);

        await quitCleanly(term, () => session.waitForDaemonExit());
      });
    },
    30_000,
  );

  test(
    "emacs keymap scheme: scrolling, C-l/M-l, C-b/C-f, C-x 3/o/0/k, and C-x C-c quit",
    async () => {
      await withSunamiSession(
        "keymaps-emacs",
        async (session) => {
          const term = await session.open(fixtures.url("/long-page"), { profile: "ghostty" });
          await term.waitForText("pos:0,0", 15_000);
          await term.waitForPixel(400, 240, [230, 50, 30], 20, 15_000);

          await term.press("ctrl+n");
          await term.press("ctrl+n");
          await term.waitForText(/pos:0,[1-9]\d*/);
          await term.press("ctrl+p");
          await term.press("ctrl+p");
          await term.waitForText("pos:0,0");

          await term.press("alt+>");
          await term.waitForPixel(400, 240, [30, 100, 230], 20);
          await term.press("alt+<");
          await term.waitForPixel(400, 240, [230, 50, 30], 20);

          // C-l navigate current buffer, C-b/C-f history back/forward.
          await term.press("ctrl+l");
          await term.waitForText("Open URL");
          await term.type(fixtures.url("/page-b"));
          await term.press("Enter");
          await term.waitForText("PageBeta");
          await term.waitForPixel(400, 240, [34, 136, 51], 20);

          await term.press("ctrl+b");
          await term.waitForPixel(400, 240, [230, 50, 30], 20);
          await term.press("ctrl+f");
          await term.waitForPixel(400, 240, [34, 136, 51], 20);

          // M-l open new buffer.
          await term.press("alt+l");
          await term.waitForText("Open URL (New Buffer)");
          await term.type(fixtures.url("/page-a"));
          await term.press("Enter");
          await term.waitForText("PageAlpha");
          await term.waitForText("[2/2]");
          await term.waitForPixel(400, 240, [204, 51, 51], 20);

          // C-x 3 vertical split, navigate right pane to /page-c, cycle C-x o.
          await term.press("ctrl+x");
          await term.press("3");
          await term.waitForText("│");

          await term.press("alt+l");
          await term.waitForText("Open URL (New Buffer)");
          await term.type(fixtures.url("/page-c"));
          await term.press("Enter");
          await term.waitForText("PageGamma");
          await term.waitForPixel(200, 240, [204, 51, 51], 20);
          await term.waitForPixel(600, 240, [34, 85, 204], 20);

          await term.press("ctrl+x");
          await term.press("o");
          await term.waitForText("PageAlpha");
          await term.press("ctrl+x");
          await term.press("o");
          await term.waitForText("PageGamma");

          // C-x 0 closes focused right pane; C-x k deletes buffer.
          await term.press("ctrl+x");
          await term.press("0");
          await term.waitForTextGone("│");
          await term.waitForPixel(200, 240, [204, 51, 51], 20);
          await term.waitForPixel(600, 240, [204, 51, 51], 20);

          await term.press("ctrl+x");
          await term.press("k");
          await term.waitForText("/2]");

          // C-x C-c quits cleanly.
          await term.press("ctrl+x");
          await term.press("ctrl+c");
          const exited = await term.waitForExit();
          expect(exited.exitCode).toBe(0);
          expect(await session.waitForDaemonExit()).toBe(0);
          await expectCleanTerminalRestore(term);
        },
        { configToml: '[keymap]\nscheme = "emacs"\n' },
      );
    },
    30_000,
  );

  test(
    "custom keymap override and reload-config hot reload reflect in *Bindings*",
    async () => {
      await withSunamiSession("keymaps-reload-config", async (session) => {
        const term = await session.open(fixtures.url("/modes"), { profile: "ghostty" });
        await term.waitForText("script:ad-loaded", 15_000);
        await term.waitForPixel(500, 240, [255, 255, 255], 20, 15_000);

        session.writeConfig('[keymap.normal]\n"g x" = "toggle-dark-mode"\n');
        await runPromptCommand(term, "reload-config");
        await term.waitForText("Reloaded config.toml");

        await term.type("gx");
        await term.waitForText(/\[[^\]]*drk[^\]]*\]/);
        await term.waitFor(async () => {
          const px = await term.pixelAt(500, 240);
          return px && px.r < 80 && px.g < 80 && px.b < 80 ? px : false;
        }, "dark mode pixels after custom g x binding");

        await runPromptCommand(term, "describe-bindings");
        await term.waitForText("KEY SEQUENCE");
        await term.press("ctrl+d");
        await term.press("ctrl+d");
        await term.press("ctrl+d");
        await term.waitForText("g x");
        expect((await term.screen()).text).toContain("toggle-dark-mode");

        await term.press("q");
        await term.waitForTextGone("KEY SEQUENCE");
        await quitCleanly(term, () => session.waitForDaemonExit());
      });
    },
    30_000,
  );
});
