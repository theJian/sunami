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

async function waitForOsc52(
  term: TerminalHarness,
  pred: string | ((s: string) => boolean),
  label = "osc52 payload",
): Promise<string> {
  return term.waitFor(async () => {
    const entries = await term.osc52();
    const hit =
      typeof pred === "string"
        ? entries.find((e) => e === pred)
        : entries.find(pred);
    return hit ?? false;
  }, label);
}

async function hasColorInBox(
  term: TerminalHarness,
  x0: number,
  y0: number,
  x1: number,
  y1: number,
  target: [number, number, number],
  tolerance = 20,
): Promise<boolean> {
  for (let y = y0; y <= y1; y += 2) {
    for (let x = x0; x <= x1; x += 2) {
      const px = await term.pixelAt(x, y);
      if (
        px &&
        Math.abs(px.r - target[0]) <= tolerance &&
        Math.abs(px.g - target[1]) <= tolerance &&
        Math.abs(px.b - target[2]) <= tolerance
      ) {
        return true;
      }
    }
  }
  return false;
}

async function expectCleanTerminalRestore(term: TerminalHarness): Promise<void> {
  const after = await term.screen();
  expect(after.modes.altScreen).toBe(false);
  expect(after.modes.mouseTracking).toBe(false);
  expect(after.modes.kittyKeyboard).toBe(0);
  expect(after.modes.cursorVisible).toBe(true);
}

describe("advanced prompt UX and hybrid hints E2E", () => {
  test(
    "set-url Open Buffer/Bookmark/History sources, M-o alt actions, M-a/M-u marks, and prompt editing",
    async () => {
      await withSunamiSession(
        "prompt-ux-set-url-editing",
        async (session) => {
          const term = await session.open(fixtures.url("/page-a"), {
            profile: "ghostty",
            cols: 120,
            rows: 28,
          });
          await term.waitForText("PageAlpha", 15_000);
          await term.waitForPixel(400, 240, [204, 51, 51], 20, 15_000);

          // Navigate to /page-b and bookmark it, then navigate to /page-c.
          await term.press("o");
          await term.waitForText("Open URL");
          await term.type(fixtures.url("/page-b"));
          await term.press("Enter");
          await term.waitForTextGone("Open URL");
          await term.waitForText("PageBeta");

          await term.press("m");
          await term.waitForText("Bookmark Tags");
          await term.type("ref");
          await term.press("Enter");
          await term.waitForTextGone("Bookmark Tags");
          await term.waitForText("Bookmarked");

          await term.press("o");
          await term.waitForText("Open URL");
          await term.type(fixtures.url("/page-c"));
          await term.press("Enter");
          await term.waitForTextGone("Open URL");
          await term.waitForText("PageGamma");

          // Open a second buffer (/interactive), then switch back to #1.
          await term.press("O");
          await term.waitForText("Open URL (New Buffer)");
          await term.type(fixtures.url("/interactive"));
          await term.press("Enter");
          await term.waitForTextGone("Open URL (New Buffer)");
          await term.waitForText("interactive");
          await term.waitForText("[2/2]");

          await term.type("[b");
          await term.waitForText("[1/2]");
          await term.waitForText("PageGamma");

          // 1. Open URL source: Open Buffer (row 0 is RawInput, Down highlights first candidate).
          await term.press("o");
          await term.waitForText("Open URL");
          await term.type("interactive");
          await term.waitForText("Open Buffer");
          await term.press("Down");
          await term.press("Enter");
          await term.waitForTextGone("Open URL");
          await term.waitForText("interactive");

          // 2. Open URL source: Bookmark.
          await term.press("o");
          await term.waitForText("Open URL");
          await term.type("PageBeta");
          await term.waitForText("Bookmark");
          await term.press("Down");
          await term.press("Enter");
          await term.waitForTextGone("Open URL");
          await term.waitForText("PageBeta");

          // 3. Open URL source: History.
          await term.press("o");
          await term.waitForText("Open URL");
          await term.type("PageAlpha");
          await term.waitForText("History");
          await term.press("Down");
          await term.press("Enter");
          await term.waitForTextGone("Open URL");
          await term.waitForText("PageAlpha");

          // 4. M-o alt action 0: Open in Split Pane.
          await term.press("o");
          await term.waitForText("Open URL");
          await term.type(fixtures.url("/page-c"));
          await term.press("alt+o");
          await term.waitForText("Open in Split Pane");
          await term.press("Enter");
          await term.waitForTextGone("Open URL");
          await term.waitForText("PageGamma");
          await term.waitFor(async () => {
            const p = await term.placements();
            return p.length >= 2 ? p : false;
          }, "split pane placement created");

          await term.press("ctrl+w");
          await term.press("q");
          await term.waitFor(async () => {
            const p = await term.placements();
            return p.length === 1 ? p : false;
          }, "split pane closed");
          await term.waitForText("PageAlpha");

          // 5. M-o alt action 1: Open in Background Buffer.
          const beforeBg = (await session.daemonStatus()).buffers;
          await term.press("o");
          await term.waitForText("Open URL");
          await term.type(fixtures.url("/page-b"));
          await term.press("alt+o");
          await term.waitForText("Open in Background Buffer");
          await term.press("Down");
          await term.press("Enter");
          await term.waitForTextGone("Open URL");
          await term.waitFor(async () => {
            const st = await session.daemonStatus();
            return st.buffers === beforeBg + 1 ? st : false;
          }, "background buffer created");
          expect((await term.screen()).text).toContain("PageAlpha");

          // 6. M-o alt action 2: Open in Private Buffer.
          await term.press("o");
          await term.waitForText("Open URL");
          await term.type(fixtures.url("/page-c"));
          await term.press("alt+o");
          await term.waitForText("Open in Private Buffer");
          await term.press("Down");
          await term.press("Down");
          await term.press("Enter");
          await term.waitForTextGone("Open URL");
          await term.waitForText("[PRIVATE]");
          await term.waitForText("PageGamma");
          await term.press("d");
          await term.waitForTextGone("[PRIVATE]");

          // 7. M-o alt action 3: Copy URL (highlight matched Bookmark row, not RawInput).
          await term.press("o");
          await term.waitForText("Open URL");
          await term.type("PageBeta");
          await term.waitForText("Bookmark");
          await term.press("Down");
          await term.press("alt+o");
          await term.waitForText("Copy URL");
          await term.press("Down");
          await term.press("Down");
          await term.press("Down");
          await term.press("Enter");
          await term.waitForTextGone("Open URL");
          await waitForOsc52(term, fixtures.url("/page-b"), "Copy URL from Open URL M-o");

          // 8. M-a (mark all) and M-u (unmark all) batch actions in Switch Buffer.
          await term.waitFor(async () => {
            const st = await session.daemonStatus();
            return st.live_runtimes >= 2 ? st : false;
          }, "at least 2 live runtimes before batch suspend check");
          const beforeLive = (await session.daemonStatus()).live_runtimes;

          await term.press("b");
          await term.waitForText("Switch Buffer");
          await term.press("alt+a");
          await term.press("alt+u");
          // Row 0 (#1) is Live; since alt+u cleared all marks, alt+o Suspend suspends only #1.
          await term.press("alt+o");
          await term.waitForText("Suspend Selected Buffer(s)");
          await term.press("Enter");
          await term.waitForTextGone("Switch Buffer");
          await term.waitFor(async () => {
            const st = await session.daemonStatus();
            return st.live_runtimes === beforeLive - 1 ? st : false;
          }, "single buffer suspended after M-u cleared M-a marks");

          // M-a without M-u marks all buffers and suspends every live runtime.
          await term.press("b");
          await term.waitForText("Switch Buffer");
          await term.press("alt+a");
          await term.press("alt+o");
          await term.waitForText("Suspend Selected Buffer(s)");
          await term.press("Enter");
          await term.waitForTextGone("Switch Buffer");
          await term.waitFor(async () => {
            const st = await session.daemonStatus();
            return st.live_runtimes === 0 ? st : false;
          }, "all buffers suspended via M-a");

          // Wake buffer #1 back before testing prompt line editing.
          await term.press("b");
          await term.waitForText("Switch Buffer");
          await term.press("Enter");
          await term.waitForTextGone("Switch Buffer");
          await term.waitFor(async () => {
            const st = await session.daemonStatus();
            return st.live_runtimes >= 1 ? st : false;
          }, "focused buffer woken");

          // 9. Prompt editing: C-a, C-e, C-k, Left, Right, Delete, CJK paste, C-g cancel.
          await term.press("o");
          await term.waitForText("Open URL");
          await term.type("abXYZef");
          await term.waitForText("> abXYZef");
          await term.press("ctrl+a");
          await term.press("Right");
          await term.press("Right");
          await term.press("Delete");
          await term.waitForText("> abYZef");
          await term.press("Right");
          await term.press("Right");
          await term.press("Left");
          await term.press("ctrl+k");
          await term.waitForText("> abY");
          await term.press("ctrl+e");
          await term.paste("東京");
          await term.waitForText("> abY東京");
          await term.press("ctrl+g");
          await term.waitForTextGone("Open URL");

          await term.type("ZQ");
          expect((await term.waitForExit()).exitCode).toBe(0);
          expect(await session.waitForDaemonExit()).toBe(0);
          await expectCleanTerminalRestore(term);
        },
        {
          configToml: "[clipboard]\nosc52 = true\n",
          env: { SUNAMI_MEMORY_CLIPBOARD: "1" },
        },
      );
    },
    45_000,
  );

  test(
    "hybrid hints: auto_follow + custom chars, Shadow DOM link & editable auto-insert, M-o alt actions, and Esc badge cleanup",
    async () => {
      await withSunamiSession(
        "prompt-ux-hybrid-hints",
        async (session) => {
          const term = await session.open(fixtures.url("/shadow-hints"), {
            profile: "ghostty",
            cols: 120,
            rows: 28,
          });
          await term.waitForText("ShadowHints", 15_000);
          await term.waitForPixel(500, 240, [240, 240, 240], 20, 15_000);

          // 1. Hint badge (#ffcb47 = [255, 203, 71]) renders at link rect and disappears on Esc.
          await term.press("f");
          await term.waitForText("Follow Hint");
          await term.waitFor(
            async () => (await hasColorInBox(term, 18, 18, 48, 40, [255, 203, 71])) ? true : false,
            "hint badge yellow pixels rendered",
          );
          await term.press("Escape");
          await term.waitForTextGone("Follow Hint");
          await term.waitFor(
            async () => !(await hasColorInBox(term, 18, 18, 48, 40, [255, 203, 71])),
            "hint badge pixels removed after Esc",
          );

          // 2. Exact hint code ("q" from hints.characters = "qwerty") auto-follows without Enter.
          await term.press("f");
          await term.waitForText("Follow Hint");
          await term.type("q");
          await term.waitForTextGone("Follow Hint");
          await term.waitForText("PageAlpha", 10_000);

          // Navigate back to /shadow-hints.
          await term.press("H");
          await term.waitForText("ShadowHints", 10_000);
          await term.waitForPixel(500, 240, [240, 240, 240], 20);

          // 3. Shadow DOM link hinting via leading-space text filter.
          await term.press("f");
          await term.waitForText("Follow Hint");
          await term.type(" Shadow Link Beta");
          await term.waitForText("Shadow Link Beta");
          await term.press("Enter");
          await term.waitForTextGone("Follow Hint");
          await term.waitForText("PageBeta", 10_000);

          // Navigate back to /shadow-hints.
          await term.press("H");
          await term.waitForText("ShadowHints", 10_000);
          await term.waitForPixel(500, 240, [240, 240, 240], 20);

          // 4. Shadow DOM editable input hinting enters INSERT mode and receives typed text.
          await term.press("f");
          await term.waitForText("Follow Hint");
          await term.type(" Shadow Field");
          await term.waitForText("Shadow Field");
          await term.press("Enter");
          await term.waitForTextGone("Follow Hint");
          await term.waitForText("INSERT");
          await term.type("hi-shadow");
          await term.waitForText("shadow-val:hi-shadow");
          await term.press("Escape");
          await term.waitForText("NORMAL");

          // 5. Hint M-o alt action: Open in Split Pane.
          await term.press("f");
          await term.waitForText("Follow Hint");
          await term.type(" Shadow Link Beta");
          await term.waitForText("Shadow Link Beta");
          await term.press("alt+o");
          await term.waitForText("Open in Split Pane");
          await term.press("Down");
          await term.press("Enter");
          await term.waitForTextGone("Follow Hint");
          await term.waitForText("PageBeta");
          await term.waitFor(async () => {
            const p = await term.placements();
            return p.length >= 2 ? p : false;
          }, "hint split pane placement created");

          await term.press("ctrl+w");
          await term.press("q");
          await term.waitFor(async () => {
            const p = await term.placements();
            return p.length === 1 ? p : false;
          }, "hint split pane closed");
          await term.waitForText("shadow-val:hi-shadow");

          // 6. Hint M-o alt action: Copy URL(s).
          await term.press("f");
          await term.waitForText("Follow Hint");
          await term.type(" Shadow Link Beta");
          await term.waitForText("Shadow Link Beta");
          await term.press("alt+o");
          await term.waitForText("Copy URL(s)");
          await term.press("Down");
          await term.press("Down");
          await term.press("Enter");
          await term.waitForTextGone("Follow Hint");
          await waitForOsc52(term, fixtures.url("/page-b"), "Copy URL from Follow Hint M-o");

          await term.type("ZQ");
          expect((await term.waitForExit()).exitCode).toBe(0);
          expect(await session.waitForDaemonExit()).toBe(0);
          await expectCleanTerminalRestore(term);
        },
        {
          configToml: [
            "[hints]",
            'characters = "qwerty"',
            "auto_follow = true",
            "",
            "[clipboard]",
            "osc52 = true",
            "",
          ].join("\n"),
          env: { SUNAMI_MEMORY_CLIPBOARD: "1" },
        },
      );
    },
    45_000,
  );
});
