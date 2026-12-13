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

async function expectCleanTerminalRestore(term: TerminalHarness): Promise<void> {
  const after = await term.screen();
  expect(after.modes.altScreen).toBe(false);
  expect(after.modes.mouseTracking).toBe(false);
  expect(after.modes.kittyKeyboard).toBe(0);
  expect(after.modes.cursorVisible).toBe(true);
}

describe("non-audible idle-sleeper protection E2E", () => {
  test(
    "dirty-form input protects background tab from idle sleep while clean sibling suspends",
    async () => {
      await withSunamiSession(
        "idle-sleeper-dirty-form",
        async (session) => {
          const term = await session.open(fixtures.url("/forms"), {
            profile: "ghostty",
            cols: 100,
            rows: 25,
          });
          await term.waitForText("Forms", 15_000);
          await term.waitForPixel(500, 240, [242, 242, 242], 20, 15_000);

          await enableMouseCapture(term);
          await term.mouseClick({ xPx: 100, yPx: 45 });
          await term.waitForText("INSERT");
          await term.type("unsaved-draft");
          await term.waitForText("val:unsaved-draft");
          await term.press("Escape");
          await term.waitForText("NORMAL");

          // Open clean background tab (/page-a) and foreground tab (/page-c).
          await term.press("O");
          await term.waitForText("Open URL (New Buffer)");
          await term.type(fixtures.url("/page-a"));
          await term.press("Enter");
          await term.waitForText("PageAlpha");

          await term.press("O");
          await term.waitForText("Open URL (New Buffer)");
          await term.type(fixtures.url("/page-c"));
          await term.press("Enter");
          await term.waitForText("PageGamma");

          await term.waitFor(async () => {
            const st = await session.daemonStatus();
            return st.live_runtimes === 2 ? st : false;
          }, "clean background tab sleeps while dirty-form tab stays live", 10_000);

          await term.press("B");
          await term.waitForText("CONTEXT");
          const lines = (await term.screen()).text.split("\n");
          const dirtyLine = lines.find((l) => l.includes("val:unsaved-draft"));
          const cleanLine = lines.find((l) => l.includes("PageAlpha"));
          const activeLine = lines.find((l) => l.includes("PageGamma"));
          expect(dirtyLine).toContain("Live");
          expect(cleanLine).toContain("Suspended");
          expect(activeLine).toContain("Live");

          await term.press("q");
          await term.waitForTextGone("CONTEXT");

          await term.type("ZQ");
          expect((await term.waitForExit()).exitCode).toBe(0);
          expect(await session.waitForDaemonExit()).toBe(0);
          await expectCleanTerminalRestore(term);
        },
        { configToml: "[general]\nsleep_after_seconds = 1\n" },
      );
    },
    35_000,
  );

  test(
    "active download protects owning background tab until cancelled, then suspends",
    async () => {
      const dlHome = fs.mkdtempSync(path.join(os.tmpdir(), "sunami-sleeper-dl-"));
      fs.mkdirSync(path.join(dlHome, "Downloads"), { recursive: true });

      try {
        await withSunamiSession(
          "idle-sleeper-active-download",
          async (session) => {
            const term = await session.open(fixtures.url("/download-sleeper-page"), {
              profile: "ghostty",
              cols: 100,
              rows: 25,
            });
            await term.waitForText("SleeperDlPage", 15_000);
            await term.waitForPixel(500, 240, [34, 51, 85], 20, 15_000);

            await term.press("f");
            await term.waitForText("Follow Hint");
            await term.type(" Sleeper");
            await term.waitForText("Start Sleeper Download");
            await term.press("Enter");

            await runCommand(term, "list-downloads");
            await term.waitForText("sleeper-dl.txt");
            await term.waitForText("InProgress");
            await term.press("q");
            await term.waitForText("SleeperDlPage");

            // Open clean canary (/page-a) and foreground (/page-c); canary sleeps while download tab stays Live.
            await term.press("O");
            await term.waitForText("Open URL (New Buffer)");
            await term.type(fixtures.url("/page-a"));
            await term.press("Enter");
            await term.waitForText("PageAlpha");

            await term.press("O");
            await term.waitForText("Open URL (New Buffer)");
            await term.type(fixtures.url("/page-c"));
            await term.press("Enter");
            await term.waitForText("PageGamma");

            await term.waitFor(async () => {
              const st = await session.daemonStatus();
              return st.live_runtimes === 2 ? st : false;
            }, "clean canary sleeps while active download tab stays live", 10_000);

            await term.press("B");
            await term.waitForText("CONTEXT");
            const beforeCancel = (await term.screen()).text.split("\n");
            expect(beforeCancel.find((l) => l.includes("SleeperDlPage"))).toContain("Live");
            expect(beforeCancel.find((l) => l.includes("PageAlpha"))).toContain("Suspended");
            await term.press("q");
            await term.waitForText("PageGamma");

            // Cancel download in *Downloads*, return to PageGamma, and verify owning tab now suspends.
            await runCommand(term, "list-downloads");
            await term.waitForText("sleeper-dl.txt");
            await term.waitForText("InProgress");
            await term.type("jjx");
            await term.waitForText("Cancelled");
            await term.press("q");
            await term.waitForText("PageGamma");

            await term.waitFor(async () => {
              const st = await session.daemonStatus();
              return st.live_runtimes === 1 ? st : false;
            }, "download tab suspends once transfer is cancelled", 10_000);

            await term.press("B");
            await term.waitForText("CONTEXT");
            const afterCancel = (await term.screen()).text.split("\n");
            expect(afterCancel.find((l) => l.includes("SleeperDlPage"))).toContain("Suspended");
            await term.press("q");

            await term.type("ZQ");
            expect((await term.waitForExit()).exitCode).toBe(0);
            expect(await session.waitForDaemonExit()).toBe(0);
            await expectCleanTerminalRestore(term);
          },
          {
            configToml: "[general]\nsleep_after_seconds = 1\n",
            env: { HOME: dlHome },
          },
        );
      } finally {
        fs.rmSync(dlHome, { recursive: true, force: true });
      }
    },
    40_000,
  );
});
