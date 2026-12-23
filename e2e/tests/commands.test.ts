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

async function runPromptCommand(term: TerminalHarness, cmd: string): Promise<void> {
  await term.press(":");
  await term.waitForText("Execute Command");
  await term.type(cmd);
  await term.press("Enter");
}

describe("sunami commands, modes, internal buffers, and CLI E2E", () => {
  test(
    "URL prompt (o, O, go prefill edit), yy/yt/p/P clipboard, and echo auto-clear",
    async () => {
      await withSunamiSession("commands-url-clipboard", async (session) => {
        const term = await session.open(fixtures.url("/page-prefix/sub"), { profile: "ghostty" });
        await term.waitForText("PagePrefixSub", 15_000);
        await term.waitForPixel(400, 240, [136, 34, 170], 20, 15_000);

        // g o prefills current URL; deleting "/sub" must navigate to /page-prefix (not re-pick open buffer).
        await term.type("go");
        await term.waitForText("Open URL");
        for (let i = 0; i < 4; i++) {
          await term.press("Backspace");
        }
        await term.press("Enter");
        await term.waitForText("PagePrefix");
        await term.waitForPixel(400, 240, [170, 136, 34], 20);

        // y u copies URL and displays echo until the next keypress.
        await term.type("yu");
        await term.waitForText("Copied:");
        await term.press("h");
        await term.waitForTextGone("Copied:");
        await term.waitForText("PagePrefix");

        // P opens clipboard URL in a new buffer.
        await term.press("P");
        await term.waitForText("[2/2]");
        await term.waitForPixel(400, 240, [170, 136, 34], 20);

        // o navigates current buffer, y t copies title, p pastes into current buffer.
        await term.press("o");
        await term.waitForText("Open URL");
        await term.type(fixtures.url("/page-a"));
        await term.press("Enter");
        await term.waitForText("PageAlpha");
        await term.waitForPixel(400, 240, [204, 51, 51], 20);

        await term.type("yt");
        await term.waitForText("Copied: PageAlpha");

        await quitCleanly(term, () => session.waitForDaemonExit());
      });
    },
    30_000,
  );

  test(
    "repeated j presses accumulate on pages with smooth scrolling",
    async () => {
      await withSunamiSession("commands-smooth-scroll", async (session) => {
        const term = await session.open(fixtures.url("/smooth-scroll"), { profile: "ghostty" });
        await term.waitForText("pos:0,0", 15_000);

        const steps = 10;
        await term.type("j".repeat(steps));
        await term.waitForText(`pos:0,${steps * 90}`);

        await quitCleanly(term, () => session.waitForDaemonExit());
      });
    },
    30_000,
  );

  test(
    "find-in-page (/, n, N, Esc), jump-to-heading (gh), and zoom (+, -, =)",
    async () => {
      await withSunamiSession("commands-find-heading-zoom", async (session) => {
        const term = await session.open(fixtures.url("/long-page"), { profile: "ghostty" });
        await term.waitForText("pos:0,0", 15_000);
        await term.waitForPixel(400, 240, [230, 50, 30], 20, 15_000);

        await term.press("/");
        await term.waitForText("Find (");
        await term.type("needle");
        await term.waitForText("Find: 1/3");
        await term.press("Enter");
        await term.waitForTextGone("Find (");
        await term.waitForText("Find: 1/3");

        await term.press("n");
        await term.waitForText("Find: 2/3");
        await term.press("N");
        await term.waitForText("Find: 1/3");

        await term.press("/");
        await term.waitForText("Find (");
        await term.type("needle");
        await term.press("Escape");
        await term.waitForTextGone("Find (");

        // Jump to Bottom Anchor heading -> blue band.
        await term.type("gh");
        await term.waitForText("Jump to Heading");
        await term.type("Bottom");
        await term.press("Enter");
        await term.waitForPixel(400, 240, [30, 100, 230], 20);

        // Zoom in/out/reset echo.
        await term.press("+");
        await term.waitForText("Zoom 110%");
        await term.press("-");
        await term.waitForText("Zoom 100%");
        await term.press("+");
        await term.waitForText("Zoom 110%");
        await term.press("=");
        await term.waitForText("Zoom 100%");

        await quitCleanly(term, () => session.waitForDaemonExit());
      });
    },
    30_000,
  );

  test(
    "bookmarks: m saves, gm opens, delete-bookmark removes",
    async () => {
      await withSunamiSession("commands-bookmarks", async (session) => {
        const term = await session.open(fixtures.url("/page-b"), { profile: "ghostty" });
        await term.waitForText("PageBeta", 15_000);
        await term.waitForPixel(400, 240, [34, 136, 51], 20, 15_000);

        await term.press("m");
        await term.waitForText("Bookmark Tags");
        await term.type("fav");
        await term.press("Enter");
        await term.waitForText("Bookmarked");

        await term.press("o");
        await term.waitForText("Open URL");
        await term.type(fixtures.url("/page-a"));
        await term.press("Enter");
        await term.waitForText("PageAlpha");
        await term.waitForPixel(400, 240, [204, 51, 51], 20);

        await term.type("gm");
        await term.waitForText("Open Bookmark");
        await term.waitForText("PageBeta");
        await term.press("Enter");
        await term.waitForText("PageBeta");
        await term.waitForPixel(400, 240, [34, 136, 51], 20);

        await runPromptCommand(term, "delete-bookmark");
        await term.waitForText("Delete Bookmark");
        await term.press("Enter");
        await term.waitForText("Deleted 1 bookmark(s)");

        await quitCleanly(term, () => session.waitForDaemonExit());
      });
    },
    30_000,
  );

  test(
    "modes: dark-mode, no-script-mode, blocker-mode + update-blocklists, reader-mode, and auto-mode",
    async () => {
      await withSunamiSession(
        "commands-modes",
        async (session) => {
          fixtures.clearRequests();
          const term = await session.open(fixtures.url("/modes"), { profile: "ghostty" });
          await term.waitForText("script:ad-loaded", 15_000);
          await term.waitForPixel(500, 240, [255, 255, 255], 20, 15_000);

          // 1. Add blocklist rule and run update-blocklists -> ad-banner.js is blocked on reload.
          const blDir = path.join(session.dataDir, "blocklists");
          fs.mkdirSync(blDir, { recursive: true });
          fs.writeFileSync(path.join(blDir, "custom.txt"), "ad-banner.js\n");
          await runPromptCommand(term, "update-blocklists");
          await term.waitForText("Updated blocklists (1 rules)");

          fixtures.clearRequests();
          await term.press("r");
          await term.waitForText("script:inline");
          expect(fixtures.requests()).not.toContain("/ad-banner.js");

          // Disable blocker-mode -> persists across reload and lets ad-banner.js load.
          await runPromptCommand(term, "toggle-blocker-mode");
          await term.waitForText("blocker-mode disabled");
          await term.press("r");
          await term.waitForText("script:ad-loaded");
          expect((await term.screen()).text).not.toContain("[blk]");

          // 2. dark-mode inverts white page and persists across reload.
          await runPromptCommand(term, "toggle-dark-mode");
          await term.waitForText("[drk]");
          await term.waitFor(async () => {
            const px = await term.pixelAt(500, 240);
            return px && px.r < 80 && px.g < 80 && px.b < 80 ? px : false;
          }, "dark-mode inverted pixel");

          await term.press("r");
          await term.waitForText("[drk]");
          await term.waitFor(async () => {
            const px = await term.pixelAt(500, 240);
            return px && px.r < 80 && px.g < 80 && px.b < 80 ? px : false;
          }, "dark-mode pixel persists after reload");

          await runPromptCommand(term, "toggle-dark-mode");
          await term.waitForTextGone("[drk]");
          await term.waitForPixel(500, 240, [255, 255, 255], 20);

          // 3. no-script-mode blocks inline & external scripts across reload.
          await runPromptCommand(term, "toggle-no-script-mode");
          await term.waitForText("[ns]");
          await term.press("r");
          await term.waitForText("ModesFixture");
          expect((await term.screen()).text).toContain("[ns]");
          expect((await term.screen()).text).not.toContain("script:");
          await runPromptCommand(term, "toggle-no-script-mode");
          await term.waitForTextGone("[ns]");

          // 4. reader-mode extracts article view and toggles cleanly back to /modes.
          await runPromptCommand(term, "toggle-reader-mode");
          await term.waitForText("[rdr]");
          await term.waitForPixel(500, 240, [22, 22, 22], 20);
          await term.press("h");
          await term.waitForText("Reader: ModesFixture");

          await runPromptCommand(term, "toggle-reader-mode");
          await term.waitForTextGone("[rdr]");
          await term.waitForPixel(500, 240, [255, 255, 255], 20);

          // 5. auto_mode enables dark-mode on /page-a and disables it on /page-b.
          await term.press("o");
          await term.waitForText("Open URL");
          await term.type(fixtures.url("/page-a"));
          await term.press("Enter");
          await term.waitForText("PageAlpha");
          await term.waitForText("[drk]");
          await term.waitForPixel(400, 240, [255, 137, 137], 25);

          await term.press("o");
          await term.waitForText("Open URL");
          await term.type(fixtures.url("/page-b"));
          await term.press("Enter");
          await term.waitForText("PageBeta");
          await term.waitForTextGone("[drk]");
          await term.waitForPixel(400, 240, [34, 136, 51], 20);

          await quitCleanly(term, () => session.waitForDaemonExit());
        },
        {
          configToml: '[[auto_mode]]\nmatch = "*://*/page-a*"\nenable = ["dark-mode"]\n',
        },
      );
    },
    30_000,
  );

  test(
    "internal buffers (*Help*, *Bindings*, *Messages*, *Buffers*, *History-Tree*, *Downloads* cancel & retry)",
    async () => {
      const dlHome = fs.mkdtempSync(path.join(os.tmpdir(), "sunami-dl-home-"));
      fs.mkdirSync(path.join(dlHome, "Downloads"), { recursive: true });
      try {
        await withSunamiSession(
          "commands-internal-buffers-downloads",
          async (session) => {
            const term = await session.open(fixtures.url("/download-page"), { profile: "ghostty" });
            await term.waitForText("Downloads", 15_000);
            await term.waitForPixel(400, 240, [51, 68, 85], 20, 15_000);

            // Check *Help*, *Bindings*, *Messages*, *Buffers*, *History-Tree*.
            await runPromptCommand(term, "help");
            await term.waitForText("Registered Commands:");
            await term.press("j");
            await term.press("q");
            await term.waitForTextGone("Registered Commands:");

            await runPromptCommand(term, "describe-bindings");
            await term.waitForText("KEY SEQUENCE");
            await term.press("q");
            await term.waitForTextGone("KEY SEQUENCE");

            await term.press("+");
            await term.waitForText("Zoom 110%");
            await term.press("=");
            await term.waitForText("Zoom 100%");

            await runPromptCommand(term, "messages");
            await term.waitForText("Sunami Messages Log:");
            await term.waitForText("Zoom 100%");
            await term.press("j");
            await term.press("j");
            await term.press("y");
            await term.waitForText("Copied: Zoom 100%");
            await term.press("q");
            await term.waitForTextGone("Sunami Messages Log:");

            await term.press("B");
            await term.waitForText("CONTEXT");
            await term.press("q");
            await term.waitForTextGone("CONTEXT");

            await term.type("gt");
            await term.waitForText("History Tree for Buffer");
            await term.press("q");
            await term.waitForTextGone("History Tree for Buffer");

            // Trigger /download-slow via hint, cancel with x, retry with r in *Downloads*.
            await term.press("f");
            await term.waitForText("Follow Hint");
            await term.type(" slow");
            await term.waitForText("Slow Download");
            await term.press("Enter");

            await runPromptCommand(term, "list-downloads");
            await term.waitForText("test-dl.txt");
            await term.waitForText("InProgress");

            // Select the download row (line 2) and cancel it with x.
            await term.type("jjx");
            await term.waitForText("Cancelled");

            // Retry with r and wait for completion + saved file contents.
            await term.press("r");
            await term.waitForText("Completed");
            const expectedDownload = "hello " + "x".repeat(4090) + "world!";
            await term.waitFor(async () => {
              const saved = path.join(dlHome, "Downloads/test-dl.txt");
              return fs.existsSync(saved) && fs.readFileSync(saved, "utf8") === expectedDownload
                ? true
                : false;
            }, "retried download written to disk");

            await quitCleanly(term, () => session.waitForDaemonExit());
          },
          { env: { HOME: dlHome } },
        );
      } finally {
        fs.rmSync(dlHome, { recursive: true, force: true });
      }
    },
    30_000,
  );

  test(
    "JS dialogs (confirm/prompt), file chooser upload, and in-pane DevTools toggle (F12)",
    async () => {
      await withSunamiSession("commands-dialogs-file-devtools", async (session) => {
        const uploadPath = path.join(session.tempDir, "hello-upload.txt");
        fs.writeFileSync(uploadPath, "upload payload");

        const term = await session.open(fixtures.url("/forms"), { profile: "ghostty", rows: 41 });
        await term.waitForText("Forms", 15_000);
        await term.waitForPixel(500, 240, [242, 242, 242], 20, 15_000);

        await term.press("F12");
        await term.waitForPlacement(ps => ps.length >= 2, "DevTools opened");
        // Chromium can restore Console with its editor focused.
        await term.press("Escape");
        await term.press("ctrl+w");
        await term.press("k");
        await term.waitForText("Forms");

        // 1. JS confirm() via Prompt Buffer.
        await term.press("f");
        await term.waitForText("Follow Hint");
        await term.type(" Confirm");
        await term.waitForText("Ask Confirm");
        await term.press("Enter");
        await term.waitForText("Confirm: Proceed?");
        await term.press("Enter");
        await term.waitForText("confirm:true");

        // 2. JS prompt() with edited answer.
        await term.press("f");
        await term.waitForText("Follow Hint");
        await term.type(" Prompt");
        await term.waitForText("Ask Prompt");
        await term.press("Enter");
        await term.waitForText("Prompt: Name?");
        await term.press("ctrl+u");
        await term.type("Alice");
        await term.press("Enter");
        await term.waitForText("prompt:Alice");

        // 3. <input type="file"> file chooser via raw path.
        await term.press("f");
        await term.waitForText("Follow Hint");
        for (let i = 0; i < 4; i++) {
          await term.press("Down");
        }
        await term.press("Enter");
        await term.waitForText("Choose File");
        await term.press("ctrl+u");
        await term.type(uploadPath);
        await term.press("Enter");
        await term.waitForText("file:hello-upload.txt");

        await term.waitForPlacement(ps => ps.length >= 2, "DevTools remained open");
        await term.press("F12");
        await term.waitForTextGone("─");
        await term.waitForPlacement(
          (ps) => ps.length === 1 && ps[0].pixelWidth === 800 && ps[0].pixelHeight === 800,
          "DevTools closed back to full single pane",
        );
        await runPromptCommand(term, "toggle-devtools");
        await term.waitForPlacement(ps => ps.length >= 2, "command opened inspector");
        await term.press("F12");
        await term.waitForText("file:hello-upload.txt");

        await quitCleanly(term, () => session.waitForDaemonExit());
      });
    },
    30_000,
  );

  test(
    "CLI RPC: daemon status, open --background, cmd toggle-dark-mode, cmd set-url, and unknown error",
    async () => {
      await withSunamiSession("commands-cli-rpc", async (session) => {
        const term = await session.open(fixtures.url("/page-a"), { profile: "ghostty" });
        await term.waitForText("PageAlpha", 15_000);
        await term.waitForPixel(400, 240, [204, 51, 51], 20, 15_000);

        const st = await session.runCli(["daemon", "status"]);
        expect(st.exitCode).toBe(0);
        const stJson = JSON.parse(st.stdout);
        expect(stJson.buffers).toBe(1);
        expect(stJson.windows).toBe(1);

        const op = await session.runCli(["open", "--background", fixtures.url("/page-b")]);
        expect(op.exitCode).toBe(0);
        await term.waitForText("[1/2]");
        expect((await term.screen()).text).toContain("PageAlpha");

        const dm = await session.runCli(["cmd", "toggle-dark-mode"]);
        expect(dm.exitCode).toBe(0);
        await term.waitForText(/\[[^\]]*drk[^\]]*\]/);

        const nav = await session.runCli(["cmd", "set-url", fixtures.url("/page-c")]);
        expect(nav.exitCode).toBe(0);
        await term.waitForText("PageGamma");

        const bad = await session.runCli(["cmd", "no-such-command"]);
        expect(bad.exitCode).toBe(1);

        await quitCleanly(term, () => session.waitForDaemonExit());
      });
    },
    30_000,
  );
});

test("DevTools drag, redock and restart preserve only the preferred layout", async () => {
  const dataDir = fs.mkdtempSync(path.join(os.tmpdir(), "sunami-devtools-"));
  const size = { cols: 101, rows: 52 };
  const layout = (term: TerminalHarness, cols: number, rows: number, side: "bottom" | "right") =>
    term.waitForPlacement(ps => ps.some(p => p.z === 0 && p.gridCols === cols && p.gridRows === rows &&
      (side === "bottom" ? p.viewportRow > 0 : p.viewportCol > 0)), `${side} inspector ${cols}x${rows}`);
  try {
    await withSunamiSession("devtools-drag", async session => {
      const term = await session.open(fixtures.url("/forms"), size);
      await term.waitForText("Forms");
      await term.mouseClick({ xPx: 90, yPx: 95 });
      await term.waitForText("btn:one");
      await term.press("F12");
      await layout(term, 101, 20, "bottom");
      await term.mouse("down", { xPx: 100, yPx: 621 }, "left");
      await term.mouse("move", { xPx: 100, yPx: 521 }, "left");
      await layout(term, 101, 25, "bottom");
      await term.mouse("up", { xPx: 100, yPx: 521 }, "left");
      const dock = async (side: string) => {
        expect((await session.runCli(["cmd", "devtools-dock-" + side])).exitCode).toBe(0);
      };
      await dock("right");
      await layout(term, 50, 51, "right");
      await term.mouse("down", { xPx: 511, yPx: 75 }, "left");
      for (const [xPx, cols] of [[5, 86], [990, 15], [715, 30]]) {
        await term.mouse("move", { xPx, yPx: 75 }, "left");
        await layout(term, cols, 51, "right");
      }
      await term.mouse("up", { xPx: 715, yPx: 75 }, "left");
      await dock("bottom");
      await layout(term, 101, 15, "bottom");
      await dock("right");
      await layout(term, 30, 51, "right");
      await term.resize(81, 41);
      await layout(term, 24, 40, "right");
      await term.resize(size.cols, size.rows);
      await layout(term, 30, 51, "right");
      await term.waitForPixel(450, 200, [34, 170, 68], 15);
      await term.mouseClick({ xPx: 90, yPx: 45 });
      await term.waitForText("[INSERT] btn:one");
      await term.type("testing");
      await term.waitForText("val:testing");
      await term.press("Escape");
      await term.press("F12");
      await term.waitForPlacement(ps => ps.length === 1 && ps[0].gridCols === size.cols, "inspector closed");
      await term.press("F12");
      await layout(term, 30, 51, "right");
      await term.press("Escape");
      await quitCleanly(term, () => session.waitForDaemonExit());
    }, { dataDir });

    for (const corrupt of [false, true]) {
      if (corrupt) fs.writeFileSync(path.join(dataDir, "devtools.json"), "invalid");
      await withSunamiSession("devtools-restore", async session => {
        const term = await session.open([], size);
        await term.waitForText("Forms");
        expect((await session.daemonStatus()).buffers).toBe(1);
        await term.press("F12");
        if (corrupt) await layout(term, 101, 20, "bottom");
        else await layout(term, 30, 51, "right");
        await term.press("F12");
        await term.waitForText("Forms");
        if (corrupt) {
          await runPromptCommand(term, "split-vertical");
          await term.waitForText("│");
          await term.press("F12");
          await layout(term, 50, 20, "bottom");
          expect((await session.runCli(["cmd", "devtools-dock-right"])).exitCode).toBe(0);
          await term.waitForPlacement(ps =>
            ps.some(p => p.z === 0 && p.viewportCol === 0 && p.gridCols === 50 && p.gridRows === 51) &&
            ps.some(p => p.z === 0 && p.viewportCol === 81 && p.gridCols === 20),
            "unrelated pane unchanged after redock");
          await term.press("F12");
          await term.waitForText("Forms");
        }
        await quitCleanly(term, () => session.waitForDaemonExit());
      }, { dataDir });
    }
  } finally {
    fs.rmSync(dataDir, { recursive: true, force: true });
  }
}, 60_000);
