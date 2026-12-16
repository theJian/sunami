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

async function expectCleanTerminalRestore(term: TerminalHarness): Promise<void> {
  const after = await term.screen();
  expect(after.modes.altScreen).toBe(false);
  expect(after.modes.mouseTracking).toBe(false);
  expect(after.modes.kittyKeyboard).toBe(0);
  expect(after.modes.cursorVisible).toBe(true);
  expect(after.modes.progress).toBeNull();
}

describe("terminal protocol compatibility E2E", () => {
  for (const enabled of [true, false]) {
    test(`mouse.enabled_on_start = ${enabled} applies per window and Alt+M toggles capture`, async () => {
      await withSunamiSession("mouse-config", async (session) => {
        const first = await session.open("about:blank");
        const check = async (term: TerminalHarness, active: boolean) => {
          if (active) return term.waitForMouseCapture();
          await term.waitFor(async () => {
            const { text, modes } = await term.screen();
            return text.includes("NORMAL") && !text.includes("[M]") &&
              !modes.mouseTracking && !modes.mousePixels && !modes.mouseSgr;
          }, "mouse capture off");
        };
        await check(first, enabled);
        await first.press("alt+m");
        await check(first, !enabled);
        const second = await session.open("");
        await check(second, enabled);
        await check(first, !enabled);
        await first.press("alt+m");
        await check(first, enabled);
        await first.type("ZQ");
        expect((await first.waitForExit()).exitCode).toBe(0);
        await expectCleanTerminalRestore(first);
      }, { configToml: `[mouse]\nenabled_on_start = ${enabled}\n` });
    }, 30_000);
  }

  for (const profile of ["ghostty", "kitty"] as const) {
    test(`${profile}: OSC 9;4 tracks the focused page and clears on completion and exit`, async () => {
      await withSunamiSession(`${profile}-progress`, async (session) => {
        const term = await session.open(fixtures.url("/loading-page"), { profile });
        await term.waitForText("pos:0,0", 15_000);
        const pending = await term.waitFor(async () => {
          const snap = await term.screen();
          return (snap.modes.progress ?? 0) >= 75 ? snap : false;
        }, "DOM ready with an image still loading");
        expect(pending.modes.progress).toBeLessThanOrEqual(95);
        expect(pending.text).toContain(`⟳${pending.modes.progress}%`);

        await term.press("r");
        await term.waitFor(async () => {
          const progress = (await term.screen()).modes.progress;
          return progress !== null && progress < 75;
        }, "reload restarts progress while the previous image is pending");

        await term.press("O");
        await term.waitForText("Open URL (New Buffer)");
        await term.type(fixtures.url("/page-a"));
        await term.press("Enter");
        await term.waitFor(async () => (await term.screen()).modes.progress === 100, "100% on success");
        await term.waitForText("PageAlpha");
        await term.waitFor(async () => (await term.screen()).modes.progress === null, "bar cleared");

        await term.type("[b");
        await term.waitForText("pos:0,0");
        await term.waitFor(async () => {
          const progress = (await term.screen()).modes.progress;
          return progress !== null && progress >= 75 && progress <= 95;
        }, "pending load visible again");
        await term.type("ZQ");
        expect((await term.waitForExit()).exitCode).toBe(0);
        await expectCleanTerminalRestore(term);
      });
    }, 30_000);
  }

  test(
    "kitty profile (N=1 transient images): render, click, prompt crop, split, and teardown",
    async () => {
      await withSunamiSession("kitty-profile-e2e", async (session) => {
        const term = await session.open(fixtures.url("/interactive"), {
          profile: "kitty",
          cols: 80,
          rows: 25,
          cellW: 10,
          cellH: 20,
        });

        await term.waitForPixel(400, 240, [230, 50, 30], 20, 15_000);
        await term.waitForPixel(160, 100, [30, 100, 230], 20);

        const initial = await term.screen();
        expect(initial.modes.kittyKeyboard).toBeGreaterThan(0);
        expect(initial.modes.mouseTracking).toBe(true);

        await term.waitForMouseCapture();
        await term.mouseClick({ xPx: 160, yPx: 100 });
        await term.waitForPixel(400, 240, [34, 170, 68], 20);

        await term.press("o");
        await term.waitForText("Open URL");
        const cropped = await term.waitForPlacement(
          (ps) => ps.some((p) => p.sourceHeight > 0 && p.sourceHeight < 480),
          "cropped placement while prompt open on kitty profile",
        );
        expect(cropped[0].sourceHeight).toBeLessThan(480);

        await term.press("Escape");
        await term.waitForPlacement(
          (ps) => ps.some((p) => p.sourceHeight === 480),
          "restored 480px placement after Escape on kitty profile",
        );

        await term.press("ctrl+w");
        await term.press("v");
        await term.waitForText("│");
        await term.waitForPlacement(
          (ps) => ps.length >= 2,
          "two placements after vertical split on kitty profile",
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
    "t=f file-medium fallback: renders, handles click, and cleans temp frame files on exit",
    async () => {
      await withSunamiSession("kitty-file-transport", async (session) => {
        const fileTmpDir = path.join(session.tempDir, "frame-tmp");
        fs.mkdirSync(fileTmpDir, { recursive: true });

        const term = await session.open(fixtures.url("/interactive"), {
          profile: {
            xtversion: "ghostty 1.3.1",
            allowShm: false,
            allowFile: true,
            allowKittyKeyboard: true,
            allowMousePixels: true,
          },
          cols: 80,
          rows: 25,
          cellW: 10,
          cellH: 20,
          env: { TMPDIR: fileTmpDir },
        });

        await term.waitForPixel(400, 240, [230, 50, 30], 20, 15_000);
        await term.waitForPixel(160, 100, [30, 100, 230], 20);

        const activeFiles = fs
          .readdirSync(fileTmpDir)
          .filter((name) => name.startsWith("sunami-frame-") && name.endsWith(".rgba"));
        expect(activeFiles.length).toBeGreaterThan(0);

        await term.waitForMouseCapture();
        await term.mouseClick({ xPx: 160, yPx: 100 });
        await term.waitForPixel(400, 240, [34, 170, 68], 20);

        await term.type("ZQ");
        const exited = await term.waitForExit();
        expect(exited.exitCode).toBe(0);
        expect(await session.waitForDaemonExit()).toBe(0);

        await expectCleanTerminalRestore(term);

        const leakedFiles = fs
          .readdirSync(fileTmpDir)
          .filter((name) => name.startsWith("sunami-frame-"));
        expect(leakedFiles).toEqual([]);
      });
    },
    30_000,
  );

  test(
    "unsupported terminal profile: exits non-zero, restores modes, and names supported terminals",
    async () => {
      await withSunamiSession("unsupported-terminal", async (session) => {
        const term = await session.open(fixtures.url("/page-a"), {
          profile: "unsupported",
          cols: 80,
          rows: 25,
        });

        const exited = await term.waitForExit(12_000);
        expect(exited.exitCode).not.toBe(0);

        const snap = await term.screen();
        expect(snap.text).toContain("Ghostty");
        expect(snap.text).toContain("Kitty");
        expect(snap.text).toContain("WezTerm");
        await expectCleanTerminalRestore(term);

        const stopRes = await session.runCli(["daemon", "stop"]);
        expect(stopRes.exitCode).toBe(0);
        expect(await session.waitForDaemonExit()).toBe(0);
      });
    },
    30_000,
  );

  test(
    "SIGINT, SIGTERM, and SIGHUP restore terminal modes without killing sunamid or sibling window",
    async () => {
      await withSunamiSession("signal-cleanup", async (session) => {
        const termKeep = await session.open(fixtures.url("/page-a"), {
          profile: "ghostty",
          cols: 80,
          rows: 25,
        });
        await termKeep.waitForText("PageAlpha", 15_000);
        await termKeep.waitForPixel(400, 240, [204, 51, 51], 20, 15_000);

        const initialPid = (await session.daemonStatus()).pid;

        for (const sig of ["SIGINT", "SIGTERM", "SIGHUP"] as const) {
          const termSig = await session.open("", {
            profile: "ghostty",
            cols: 80,
            rows: 25,
          });
          try {
            await termSig.waitForText("PageAlpha", 10_000);
            await termSig.waitForPixel(400, 240, [204, 51, 51], 20, 10_000);
            await termSig.waitForMouseCapture();

            await termSig.signal(sig);
            await termSig.waitForExit(10_000);

            await expectCleanTerminalRestore(termSig);

            const st = await session.daemonStatus();
            expect(st.pid).toBe(initialPid);
            expect(st.engine_alive).toBe(true);
            expect(st.windows).toBe(1);

            await termKeep.press("o");
            await termKeep.waitForText("Open URL");
            await termKeep.press("Escape");
            await termKeep.waitForTextGone("Open URL");
          } finally {
            await termSig.close();
          }
        }

        await termKeep.type("ZQ");
        const exited = await termKeep.waitForExit();
        expect(exited.exitCode).toBe(0);
        expect(await session.waitForDaemonExit()).toBe(0);
        await expectCleanTerminalRestore(termKeep);
      });
    },
    40_000,
  );

  test(
    "clipboard.osc52 = true emits decoded OSC 52 payloads on yu and yt",
    async () => {
      await withSunamiSession(
        "osc52-copy",
        async (session) => {
          const pageUrl = fixtures.url("/page-a");
          const term = await session.open(pageUrl, {
            profile: "ghostty",
            cols: 80,
            rows: 25,
          });

          await term.waitForText("PageAlpha", 15_000);
          await term.waitForPixel(400, 240, [204, 51, 51], 20, 15_000);

          await term.type("yu");
          const urlCopies = await term.waitFor(async () => {
            const list = await term.osc52();
            return list.includes(pageUrl) ? list : false;
          }, "OSC 52 URL payload after yu");
          expect(urlCopies).toContain(pageUrl);

          await term.type("yt");
          const titleCopies = await term.waitFor(async () => {
            const list = await term.osc52();
            return list.includes("PageAlpha") ? list : false;
          }, "OSC 52 title payload after yt");
          expect(titleCopies).toContain("PageAlpha");

          await term.type("ZQ");
          const exited = await term.waitForExit();
          expect(exited.exitCode).toBe(0);
          expect(await session.waitForDaemonExit()).toBe(0);
        },
        { configToml: "[clipboard]\nosc52 = true\n" },
      );
    },
    30_000,
  );
});
