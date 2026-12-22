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

function parseAudioTick(screenText: string): number | null {
  const m = /audio:playing:(\d+)/.exec(screenText);
  return m ? Number.parseInt(m[1], 10) : null;
}

describe("sunami sounds and audible-tab protection E2E", () => {
  test(
    "HTML5 <audio> and Web Audio API playback start, advance, and stop via user interaction",
    async () => {
      await withSunamiSession("sounds-playback", async (session) => {
        const term = await session.open(fixtures.url("/audio-html5"), { profile: "ghostty" });
        await term.waitForText("audio:idle", 15_000);
        await term.waitForPixel(400, 240, [230, 50, 30], 20, 15_000);

        await term.press("f");
        await term.waitForText("Follow Hint");
        await term.type(" Play");
        await term.press("Enter");
        await term.waitForText(/audio:playing:\d+/);
        await term.waitForPixel(400, 240, [34, 170, 68], 20);

        const t1 = parseAudioTick((await term.screen()).text) ?? 0;
        await term.waitFor(async () => {
          const t2 = parseAudioTick((await term.screen()).text);
          return t2 !== null && t2 > t1 ? t2 : false;
        }, "HTML5 audio playback clock advances");

        // Open Web Audio test page in a new tab and start 440Hz oscillator.
        await term.press("O");
        await term.waitForText("Open URL (New Buffer)");
        await term.type(fixtures.url("/audio-webaudio"));
        await term.press("Enter");
        await term.waitForText("webaudio:idle");
        await term.waitForPixel(400, 240, [230, 50, 30], 20);

        await term.press("f");
        await term.waitForText("Follow Hint");
        await term.type(" Start");
        await term.press("Enter");
        await term.waitForText("webaudio:running:true");
        await term.waitForPixel(400, 240, [34, 170, 68], 20);

        await term.press("f");
        await term.waitForText("Follow Hint");
        await term.type(" Stop");
        await term.press("Enter");
        await term.waitForText("webaudio:stopped");
        await term.waitForPixel(400, 240, [230, 50, 30], 20);

        await quitCleanly(term, () => session.waitForDaemonExit());
      });
    },
    30_000,
  );

  test(
    "background audio continues playing and protects audible tab from idle sleep until paused",
    async () => {
      await withSunamiSession(
        "sounds-audible-sleep-protection",
        async (session) => {
          const term = await session.open(fixtures.url("/audio-html5"), { profile: "ghostty" });
          await term.waitForText("audio:idle", 15_000);
          await term.waitForPixel(400, 240, [230, 50, 30], 20, 15_000);

          await term.press("f");
          await term.waitForText("Follow Hint");
          await term.type(" Play");
          await term.press("Enter");
          await term.waitForText(/audio:playing:\d+/);
          const tBefore = parseAudioTick((await term.screen()).text) ?? 0;

          // Open two silent tabs; Tab 2 (/page-a) becomes an idle background tab.
          await term.press("O");
          await term.waitForText("Open URL (New Buffer)");
          await term.type(fixtures.url("/page-a"));
          await term.press("Enter");
          await term.waitForText("PageAlpha");
          await term.waitForPixel(400, 240, [204, 51, 51], 20);

          await term.press("O");
          await term.waitForText("Open URL (New Buffer)");
          await term.type(fixtures.url("/page-c"));
          await term.press("Enter");
          await term.waitForText("PageGamma");
          await term.waitForPixel(400, 240, [34, 85, 204], 20);

          // Silent background Tab 2 sleeps while audible Tab 1 stays live.
          await term.waitFor(async () => {
            const st = await session.daemonStatus();
            return st.live_runtimes === 2 ? st : false;
          }, "silent background tab sleeps while audible tab remains live", 10_000);

          await term.press("B");
          await term.waitForText("CONTEXT");
          const bufLines = (await term.screen()).text.split("\n");
          const audioLine = bufLines.find((l) => l.includes("audio:playing:"));
          const silentLine = bufLines.find((l) => l.includes("PageAlpha"));
          expect(audioLine).toContain("Live");
          expect(silentLine).toContain("Suspended");

          // Focus Tab 1 via *Buffers* and confirm background playback kept advancing.
          await term.type("ggjj");
          await term.press("Enter");
          await term.waitForText(/audio:playing:\d+/);
          await term.waitForPixel(400, 240, [34, 170, 68], 20);
          const tAfter = parseAudioTick((await term.screen()).text) ?? 0;
          expect(tAfter).toBeGreaterThan(tBefore);

          // Pause audio, return to Tab 3, and wait past Chromium's ~2s audible hold window.
          await term.press("f");
          await term.waitForText("Follow Hint");
          await term.type(" Pause");
          await term.press("Enter");
          await term.waitForText(/audio:paused:\d+/);
          await term.waitForPixel(400, 240, [230, 50, 30], 20);

          await term.type("]b]b");
          await term.waitForText("PageGamma");
          await term.waitForPixel(400, 240, [34, 85, 204], 20);

          await term.waitFor(async () => {
            const st = await session.daemonStatus();
            return st.live_runtimes === 1 ? st : false;
          }, "paused audio tab suspends after audible hold expires", 10_000);

          await term.press("B");
          await term.waitForText("CONTEXT");
          const pausedLine = (await term.screen()).text
            .split("\n")
            .find((l) => l.includes("audio:paused:"));
          expect(pausedLine).toContain("Suspended");
          await term.press("q");
          await term.waitForTextGone("CONTEXT");

          await quitCleanly(term, () => session.waitForDaemonExit());
        },
        { configToml: "[general]\nsleep_after_seconds = 1\n" },
      );
    },
    35_000,
  );

  test(
    "closing an audible tab destroys its runtime cleanly and focuses remaining tab",
    async () => {
      await withSunamiSession("sounds-close-audible", async (session) => {
        const term = await session.open(fixtures.url("/audio-html5"), { profile: "ghostty" });
        await term.waitForText("audio:idle", 15_000);
        await term.waitForPixel(400, 240, [230, 50, 30], 20, 15_000);

        await term.press("f");
        await term.waitForText("Follow Hint");
        await term.type(" Play");
        await term.press("Enter");
        await term.waitForText(/audio:playing:\d+/);

        await term.press("O");
        await term.waitForText("Open URL (New Buffer)");
        await term.type(fixtures.url("/page-b"));
        await term.press("Enter");
        await term.waitForText("PageBeta");
        await term.waitForPixel(400, 240, [34, 136, 51], 20);
        expect((await session.daemonStatus()).live_runtimes).toBe(2);

        await term.type("[b");
        await term.waitForText(/audio:playing:\d+/);
        await term.type("Dy");

        await term.waitForText("PageBeta");
        await term.waitForText("[1/1]");
        await term.waitForPixel(400, 240, [34, 136, 51], 20);
        expect((await session.daemonStatus()).live_runtimes).toBe(1);

        await quitCleanly(term, () => session.waitForDaemonExit());
      });
    },
    30_000,
  );
});
