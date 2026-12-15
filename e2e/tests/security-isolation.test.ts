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

async function runCommand(term: TerminalHarness, cmd: string): Promise<void> {
  await term.press(":");
  await term.waitForText("Execute Command");
  await term.type(cmd);
  await term.press("Enter");
}

async function clickHintByText(term: TerminalHarness, query: string): Promise<void> {
  await term.press("f");
  await term.waitForText("Follow Hint");
  await term.type(` ${query}`);
  await term.waitForText(query);
  await term.press("Enter");
}

async function expectCleanTerminalRestore(term: TerminalHarness): Promise<void> {
  const after = await term.screen();
  expect(after.modes.altScreen).toBe(false);
  expect(after.modes.mouseTracking).toBe(false);
  expect(after.modes.kittyKeyboard).toBe(0);
  expect(after.modes.cursorVisible).toBe(true);
}

describe("browser security and storage isolation E2E", () => {
  test(
    "profiles with formerly colliding names isolate cookies and local storage at the same origin",
    async () => {
      await withSunamiSession("security-profile-storage-identity", async (session) => {
        const writer = await session.open(fixtures.url("/private-parent?set=secret42"), {
          args: ["--profile", "work.one"],
          cols: 110,
        });
        await writer.waitForText("priv:secret42", 15_000);

        const other = await session.open(fixtures.url("/private-child"), {
          args: ["--profile", "work_one"],
          cols: 110,
        });
        await other.waitForText("pchild:none:ck0", 10_000);

        const same = await session.open(fixtures.url("/private-child"), {
          args: ["--profile", "work.one"],
          cols: 110,
        });
        await same.waitForText("pchild:secret42:ck1", 10_000);
      });
    },
    40_000,
  );

  test(
    "clean User-Agent, sandbox isolation, and per-buffer blocker/no-script mode isolation",
    async () => {
      await withSunamiSession(
        "security-ua-sandbox-modes",
        async (session) => {
          const term = await session.open(fixtures.url("/security-check"), {
            profile: "ghostty",
            cols: 100,
            rows: 25,
          });
          await term.waitForText("sec:ua=true:sb=true", 15_000);
          await term.waitForPixel(500, 240, [34, 170, 68], 20, 15_000);

          // Tab 1 and Tab 2 share default profile; both block /ad-banner.js initially.
          await term.press("o");
          await term.waitForText("Open URL");
          await term.type(fixtures.url("/modes"));
          await term.press("Enter");
          await term.waitForText("script:inline", 10_000);
          await term.waitForText("[blk]");

          await term.press("O");
          await term.waitForText("Open URL (New Buffer)");
          await term.type(fixtures.url("/modes"));
          await term.press("Enter");
          await term.waitForText("script:inline", 10_000);
          await term.waitForText("[2/2]");

          // Disable blocker-mode only on Tab 2 -> /ad-banner.js runs on Tab 2.
          await runCommand(term, "toggle-blocker-mode");
          await term.waitForText("blocker-mode disabled");
          await term.press("r");
          await term.waitForText("script:ad-loaded", 10_000);

          // Tab 1 still has blocker-mode active and blocks /ad-banner.js.
          await term.type("[b");
          await term.waitForText("[1/2]");
          await term.press("r");
          await term.waitForText("script:inline", 10_000);
          expect((await term.screen()).text).not.toContain("script:ad-loaded");
          await term.waitForText("[blk]");

          // Enable no-script-mode only on Tab 1 -> Tab 1 blocks all scripts cleanly.
          await runCommand(term, "toggle-no-script-mode");
          await term.waitForText(/\[[^\]]*\bns\b[^\]]*\]/);
          await term.press("r");
          await term.waitForText("ModesFixture", 10_000);
          expect((await term.screen()).text).not.toContain("script:");

          // Tab 2 continues running scripts uninhibited.
          await term.type("]b");
          await term.waitForText("[2/2]");
          await term.press("r");
          await term.waitForText("script:ad-loaded", 10_000);

          await term.type("ZQ");
          expect((await term.waitForExit()).exitCode).toBe(0);
          expect(await session.waitForDaemonExit()).toBe(0);
          await expectCleanTerminalRestore(term);
        },
        { blocklists: { "test.txt": "ad-banner.js\n" } },
      );
    },
    40_000,
  );

  test(
    "private popup shares storage across sibling close and wipes on last owner close",
    async () => {
      await withSunamiSession("security-private-storage-lifetime", async (session) => {
        const term = await session.open(fixtures.url("/page-a"), {
          profile: "ghostty",
          cols: 100,
          rows: 25,
        });
        await term.waitForText("PageAlpha", 15_000);
        await term.waitForPixel(500, 240, [204, 51, 51], 20, 15_000);

        await runCommand(term, "new-private-buffer");
        await term.waitForText("[PRIVATE]");
        await term.waitForText("[2/2]");

        await term.press("o");
        await term.waitForText("Open URL");
        await term.type(fixtures.url("/private-parent?set=secret42"));
        await term.press("Enter");
        await term.waitForText("priv:secret42", 10_000);

        // Open private popup -> shares parent private localStorage + cookie.
        await clickHintByText(term, "Open Private Popup");
        await term.waitForText("pchild:secret42:ck1", 10_000);
        await term.waitForText("[PRIVATE]");
        await term.waitForText("[3/3]");

        // Closing the window.open child returns to parent context cleanly.
        await term.press("d");
        await term.waitForText("[1/2]");
        await term.type("]b");
        await term.waitForText("[2/2]");
        await term.waitForText("priv:secret42");

        // Open an independent sibling in the same Private context via F (follow-hint-new-buffer),
        // then close the parent buffer and confirm shared private storage survives on the sibling.
        await term.press("F");
        await term.waitForText("Follow Hint (New Buffer)");
        await term.type(" Open Private Tab");
        await term.waitForText("Open Private Tab");
        await term.press("Enter");
        await term.waitForText("[2/3]");

        await term.type("]b");
        await term.waitForText("[3/3]");
        await term.waitForText("pchild:secret42:ck1", 10_000);
        await term.waitForText("[PRIVATE]");

        await term.type("[b");
        await term.waitForText("priv:secret42");
        await term.press("d");
        await term.waitForText("[1/2]");
        await term.type("]b");
        await term.waitForText("[2/2]");
        await term.waitForText("[PRIVATE]");
        await term.waitForText("pchild:secret42:ck1");
        await term.press("r");
        await term.waitForText("pchild:secret42:ck1", 10_000);

        // Close last buffer in that private context -> releases/wipes partition; next private starts fresh.
        await term.press("d");
        await term.waitForText("[1/1]");
        await term.waitForText("PageAlpha");

        await runCommand(term, "new-private-buffer");
        await term.waitForText("[PRIVATE]");
        await term.press("o");
        await term.waitForText("Open URL");
        await term.type(fixtures.url("/private-parent"));
        await term.press("Enter");
        await term.waitForText("priv:none", 10_000);

        await term.type("ZQ");
        expect((await term.waitForExit()).exitCode).toBe(0);
        expect(await session.waitForDaemonExit()).toBe(0);
        await expectCleanTerminalRestore(term);
      });
    },
    40_000,
  );

  test(
    "open_popup_in_background = true keeps target=_blank background while featured window.open stays foreground",
    async () => {
      await withSunamiSession(
        "security-open-popup-background",
        async (session) => {
          const term = await session.open(fixtures.url("/popup-bg-test"), {
            profile: "ghostty",
            cols: 100,
            rows: 25,
          });
          await term.waitForText("PopupBgTest", 15_000);
          await term.waitForText("[1/1]");
          await term.waitForPixel(500, 240, [34, 68, 102], 20, 15_000);

          // Real mouse click on target="_blank" link has Chromium user activation and opens background buffer.
          await enableMouseCapture(term);
          await term.mouseClick({ xPx: 100, yPx: 35 });
          await term.waitFor(
            async () => ((await session.daemonStatus()).buffers === 2 ? true : false),
            "background buffer created by target=_blank link",
            10_000,
          );
          expect((await term.screen()).text).toContain("PopupBgTest");

          await term.press("b");
          await term.waitForText("PageBeta");
          await term.press("Escape");
          await term.waitForText("[1/2]");
          expect((await term.screen()).text).toContain("PopupBgTest");

          // Featured window.open opens foreground and inherits window.opener.
          await clickHintByText(term, "Featured Popup");
          await term.waitForText("feat-ok:sid=bgparent", 10_000);

          await term.type("ZQ");
          expect((await term.waitForExit()).exitCode).toBe(0);
          expect(await session.waitForDaemonExit()).toBe(0);
          await expectCleanTerminalRestore(term);
        },
        { configToml: "[general]\nopen_popup_in_background = true\n" },
      );
    },
    35_000,
  );
});
