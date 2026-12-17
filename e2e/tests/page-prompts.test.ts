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

describe("page prompt and file chooser edge-case E2E", () => {
  test(
    "JS dialogs: alert, confirm Esc/M-o dismiss, prompt Esc, FIFO overlap, and navigate/close auto-dismiss",
    async () => {
      await withSunamiSession("page-prompts-dialogs", async (session) => {
        const term = await session.open(fixtures.url("/dialogs-edge"), {
          profile: "ghostty",
          cols: 100,
          rows: 25,
        });
        await term.waitForText("DialogsEdge", 15_000);
        await term.waitForPixel(600, 240, [238, 238, 238], 20, 15_000);

        // 1. alert() accept.
        await clickHintByText(term, "Trigger Alert");
        await term.waitForText("Alert: Hello Alert", 10_000);
        await term.press("Enter");
        await term.waitForTextGone("Alert: Hello Alert");
        await term.waitForText("alert:done");

        // 2. confirm() dismiss via Esc -> false.
        await clickHintByText(term, "Trigger Confirm");
        await term.waitForText("Confirm: Confirm Action?");
        await term.press("Escape");
        await term.waitForTextGone("Confirm: Confirm Action?");
        await term.waitForText("confirm:false");

        // 3. confirm() dismiss via M-o Cancel / Dismiss -> false.
        await clickHintByText(term, "Trigger Confirm");
        await term.waitForText("Confirm: Confirm Action?");
        await term.press("alt+o");
        await term.waitForText("Cancel / Dismiss");
        await term.press("Enter");
        await term.waitForTextGone("Confirm: Confirm Action?");
        await term.waitForText("confirm:false");

        // 4. prompt() cancel via Esc -> null.
        await clickHintByText(term, "Trigger Prompt");
        await term.waitForText("Prompt: Enter Value?");
        await term.press("Escape");
        await term.waitForTextGone("Prompt: Enter Value?");
        await term.waitForText("prompt:null");

        // 5. FIFO queueing of overlapping page prompts (permission + queued alert).
        await clickHintByText(term, "Trigger Overlap");
        await term.waitForText("Permission Request", 10_000);
        await Bun.sleep(250);
        expect((await term.screen()).text).toContain("Permission Request");
        expect((await term.screen()).text).not.toContain("Queued Second");

        await term.press("Enter");
        await term.waitForText("Alert: Queued Second", 10_000);
        await term.press("Enter");
        await term.waitForTextGone("Alert: Queued Second");
        await term.waitForText("overlap:done", 10_000);

        // 6. Navigating while a non-blocking file-chooser prompt is pending auto-cancels on NavigationCommitted.
        await clickHintByText(term, "Upload Multi");
        await term.waitForText("Choose File(s) [Tab: mark]");
        const navRes = await session.runCli(["cmd", "set-url", fixtures.url("/page-b")]);
        expect(navRes.exitCode).toBe(0);
        await term.waitForTextGone("Choose File(s) [Tab: mark]");
        await term.waitForText("PageBeta", 10_000);
        await term.waitForPixel(500, 240, [34, 136, 51], 20);

        // 7. Closing a buffer with a pending JS dialog auto-cancels without leaking to Tab 2.
        await term.press("O");
        await term.waitForText("Open URL (New Buffer)");
        await term.type(fixtures.url("/dialogs-edge"));
        await term.press("Enter");
        await term.waitForText("DialogsEdge", 10_000);
        await term.waitForText("[2/2]");

        await clickHintByText(term, "Trigger Confirm");
        await term.waitForText("Confirm: Confirm Action?");

        const closeRes = await session.runCli(["cmd", "delete-current-buffer"]);
        expect(closeRes.exitCode).toBe(0);
        await term.waitForTextGone("Confirm: Confirm Action?");
        await term.waitForText("[1/1]");
        await term.waitForText("PageBeta");
        await term.waitForPixel(500, 240, [34, 136, 51], 20);

        await term.type("ZQ");
        expect((await term.waitForExit()).exitCode).toBe(0);
        expect(await session.waitForDaemonExit()).toBe(0);
        await expectCleanTerminalRestore(term);
      });
    },
    45_000,
  );

  test(
    "file-chooser: Esc cancel, candidate pick from ~/Downloads, and multiple Tab mark upload",
    async () => {
      const dlHome = fs.mkdtempSync(path.join(os.tmpdir(), "sunami-fc-home-"));
      const downloadsDir = path.join(dlHome, "Downloads");
      fs.mkdirSync(downloadsDir, { recursive: true });
      fs.writeFileSync(path.join(downloadsDir, "alpha.txt"), "alpha content");
      fs.writeFileSync(path.join(downloadsDir, "beta.txt"), "beta content");

      try {
        await withSunamiSession(
          "page-prompts-file-chooser",
          async (session) => {
            const term = await session.open(fixtures.url("/dialogs-edge"), {
              profile: "ghostty",
              cols: 100,
              rows: 25,
            });
            await term.waitForText("DialogsEdge", 15_000);
            await term.waitForPixel(600, 240, [238, 238, 238], 20, 15_000);

            // 1. Esc cancels file chooser leaving files.length === 0 and page responsive.
            await clickHintByText(term, "Upload Multi");
            await term.waitForText("Choose File(s) [Tab: mark]", 10_000);
            await term.waitForText("alpha.txt");
            await term.press("Escape");
            await term.waitForTextGone("Choose File(s) [Tab: mark]");

            await clickHintByText(term, "Check Files");
            await term.waitForText("filecount:0");

            // 2. Single candidate pick from ~/Downloads without raw path entry.
            await clickHintByText(term, "Upload Multi");
            await term.waitForText("Choose File(s) [Tab: mark]", 10_000);
            await term.type("alpha.txt");
            await term.waitForText("alpha.txt");
            await term.press("Enter");
            await term.waitForTextGone("Choose File(s) [Tab: mark]");
            await term.waitForText("files:alpha.txt:1");

            // 3. Mark both files. Include Downloads/ so the random home path can't match both queries.
            await clickHintByText(term, "Upload Multi");
            await term.waitForText("Choose File(s) [Tab: mark]", 10_000);
            await term.type("Downloads/alpha.txt");
            await term.press("Tab");
            await term.press("ctrl+u");
            await term.type("Downloads/beta.txt");
            await term.press("Tab");
            await term.press("Enter");
            await term.waitForTextGone("Choose File(s) [Tab: mark]");
            await term.waitForText("files:alpha.txt,beta.txt:2");

            await term.type("ZQ");
            expect((await term.waitForExit()).exitCode).toBe(0);
            expect(await session.waitForDaemonExit()).toBe(0);
            await expectCleanTerminalRestore(term);
          },
          { env: { HOME: dlHome } },
        );
      } finally {
        fs.rmSync(dlHome, { recursive: true, force: true });
      }
    },
    40_000,
  );
});
