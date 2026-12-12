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

function buildValidTwoTabBackupJson(urlA: string, urlB: string): string {
  return JSON.stringify({
    schema_version: 1,
    buffers: [
      {
        id: 1,
        context: { kind: "profile", name: "default" },
        history: {
          nodes: {
            "1": {
              id: 1,
              parent: null,
              children: [],
              url: urlA,
              title: "PageAlpha",
              visited_at: 1_700_000_001,
              scroll_pos: [0, 0],
            },
          },
          root: 1,
          current: 1,
          next_id: 2,
          last_active_child: {},
        },
        modes: ["blocker-mode"],
        is_pinned: false,
      },
      {
        id: 2,
        context: { kind: "profile", name: "default" },
        history: {
          nodes: {
            "1": {
              id: 1,
              parent: null,
              children: [],
              url: urlB,
              title: "PageBeta",
              visited_at: 1_700_000_002,
              scroll_pos: [0, 0],
            },
          },
          root: 1,
          current: 1,
          next_id: 2,
          last_active_child: {},
        },
        modes: ["blocker-mode"],
        is_pinned: false,
      },
    ],
    windows: [
      {
        context: { kind: "profile", name: "default" },
        layout: { Buffer: { id: 2, focused: true } },
      },
    ],
    active_buffer_id: 2,
  });
}

describe("session recovery and SQLite restart persistence E2E", () => {
  test(
    "nested split layout and non-first focus restore per profile across restart, plus restore_session = none",
    async () => {
      const persistRoot = fs.mkdtempSync(path.join(os.tmpdir(), "sunami-split-restore-"));
      const dataDir = path.join(persistRoot, "data");
      const configDir = path.join(persistRoot, "config");

      try {
        // Session 1: default has nested split (left Alpha, top-right Beta, bottom-right Gamma focused);
        // work has vertical split (left PagePrefix, right PagePrefixSub focused).
        await withSunamiSession(
          "session-split-restore-1",
          async (session) => {
            const termDef = await session.open(fixtures.url("/page-a"), {
              profile: "ghostty",
              cols: 100,
              rows: 25,
            });
            await termDef.waitForText("PageAlpha", 15_000);
            await termDef.waitForPixel(500, 240, [204, 51, 51], 20, 15_000);

            await termDef.press("ctrl+w");
            await termDef.press("v");
            await termDef.waitForText("│");

            await termDef.press("O");
            await termDef.waitForText("Open URL (New Buffer)");
            await termDef.type(fixtures.url("/page-b"));
            await termDef.press("Enter");
            await termDef.waitForText("PageBeta");

            await termDef.press("ctrl+w");
            await termDef.press("s");
            await termDef.waitForText("─");

            await termDef.press("O");
            await termDef.waitForText("Open URL (New Buffer)");
            await termDef.type(fixtures.url("/page-c"));
            await termDef.press("Enter");
            await termDef.waitForText("PageGamma");
            await termDef.waitForPixel(250, 240, [204, 51, 51], 20);
            await termDef.waitForPixel(750, 100, [34, 136, 51], 20);
            await termDef.waitForPixel(750, 360, [34, 85, 204], 20);

            const termWork = await session.open(
              [fixtures.url("/page-prefix"), fixtures.url("/page-prefix/sub")],
              {
                profile: "ghostty",
                cols: 100,
                rows: 25,
                args: ["--profile", "work"],
              },
            );
            await termWork.waitForText("[work]", 15_000);
            await termWork.waitForText("PagePrefix");

            await termWork.press("ctrl+w");
            await termWork.press("v");
            await termWork.waitForText("│");
            await termWork.type("]b");
            await termWork.waitForText("PagePrefixSub");
            await termWork.waitForPixel(250, 240, [170, 136, 34], 20);
            await termWork.waitForPixel(750, 240, [136, 34, 170], 20);

            // Quit via ZQ while both profile windows are attached so both layouts are saved.
            await termDef.type("ZQ");
            expect((await termDef.waitForExit()).exitCode).toBe(0);
            expect((await termWork.waitForExit()).exitCode).toBe(0);
            expect(await session.waitForDaemonExit()).toBe(0);
          },
          { dataDir, configDir },
        );

        // Session 2 (lazy restore): exact split topology and non-first focus restore per profile.
        await withSunamiSession(
          "session-split-restore-2",
          async (session) => {
            const termDef = await session.open("", {
              profile: "ghostty",
              cols: 100,
              rows: 25,
            });
            await termDef.waitForText("│", 15_000);
            await termDef.waitForText("─", 15_000);
            await termDef.waitForText("PageGamma", 15_000);
            await termDef.waitForPlacement(
              (ps) => ps.length >= 3,
              "three restored nested split placements",
              15_000,
            );
            await termDef.waitForPixel(250, 240, [204, 51, 51], 20);
            await termDef.waitForPixel(750, 100, [34, 136, 51], 20);
            await termDef.waitForPixel(750, 360, [34, 85, 204], 20);

            const termWork = await session.open("", {
              profile: "ghostty",
              cols: 100,
              rows: 25,
              args: ["--profile", "work"],
            });
            await termWork.waitForText("[work]", 15_000);
            await termWork.waitForText("│", 15_000);
            await termWork.waitForText("PagePrefixSub", 15_000);
            await termWork.waitForPlacement(
              (ps) => ps.length >= 2,
              "two restored work split placements",
              15_000,
            );
            await termWork.waitForPixel(250, 240, [170, 136, 34], 20);
            await termWork.waitForPixel(750, 240, [136, 34, 170], 20);

            await termDef.type("ZQ");
            expect((await termDef.waitForExit()).exitCode).toBe(0);
            expect((await termWork.waitForExit()).exitCode).toBe(0);
            expect(await session.waitForDaemonExit()).toBe(0);
          },
          { dataDir, configDir },
        );

        // Session 3 (restore_session = "none"): starts fresh with zero restored tabs or splits.
        await withSunamiSession(
          "session-restore-none",
          async (session) => {
            const term = await session.open(fixtures.url("/page-prefix"), {
              profile: "ghostty",
              cols: 100,
              rows: 25,
            });
            await term.waitForText("PagePrefix", 15_000);
            await term.waitForText("[1/1]");
            const snap = await term.screen();
            expect(snap.text).not.toContain("│");
            expect(snap.text).not.toContain("─");
            expect((await session.daemonStatus()).buffers).toBe(1);

            await term.type("ZQ");
            expect((await term.waitForExit()).exitCode).toBe(0);
            expect(await session.waitForDaemonExit()).toBe(0);
            await expectCleanTerminalRestore(term);
          },
          {
            dataDir,
            configDir,
            configToml: '[general]\nrestore_session = "none"\n',
          },
        );
      } finally {
        fs.rmSync(persistRoot, { recursive: true, force: true });
      }
    },
    55_000,
  );

  test(
    "corrupt JSON and future schema_version = 999 set aside session.json, restore .bak, and log to *Messages*",
    async () => {
      const backup = buildValidTwoTabBackupJson(fixtures.url("/page-a"), fixtures.url("/page-b"));

      for (const scenario of [
        {
          name: "corrupt-json",
          brokenPayload: "{not valid json!!!",
          expectedMsgSubstr: "Set aside unreadable/newer session",
        },
        {
          name: "future-schema",
          brokenPayload: JSON.stringify({ schema_version: 999, buffers: [], windows: [] }),
          expectedMsgSubstr: "Set aside unreadable/newer session",
        },
      ]) {
        const root = fs.mkdtempSync(path.join(os.tmpdir(), `sunami-${scenario.name}-`));
        const dataDir = path.join(root, "data");
        const configDir = path.join(root, "config");
        fs.mkdirSync(dataDir, { recursive: true });
        fs.mkdirSync(configDir, { recursive: true });
        fs.writeFileSync(path.join(dataDir, "session.json"), scenario.brokenPayload);
        fs.writeFileSync(path.join(dataDir, "session.json.bak"), backup);

        try {
          await withSunamiSession(
            `session-recovery-${scenario.name}`,
            async (session) => {
              const term = await session.open("", {
                profile: "ghostty",
                cols: 120,
                rows: 25,
              });
              await term.waitForText("PageBeta", 15_000);
              await term.waitForText("[2/2]", 15_000);
              await term.waitForPixel(600, 240, [34, 136, 51], 20, 15_000);

              const corruptFiles = fs
                .readdirSync(dataDir)
                .filter((name) => /^session\.corrupt\.\d+\.json$/.test(name));
              expect(corruptFiles).toHaveLength(1);
              expect(fs.readFileSync(path.join(dataDir, corruptFiles[0]), "utf8")).toBe(
                scenario.brokenPayload,
              );

              await runCommand(term, "messages");
              await term.waitForText(scenario.expectedMsgSubstr);
              await term.waitForText("Recovered session from session.json.bak");
              await term.press("q");
              await term.waitForTextGone("Recovered session from session.json.bak");

              await term.type("ZQ");
              expect((await term.waitForExit()).exitCode).toBe(0);
              expect(await session.waitForDaemonExit()).toBe(0);
              await expectCleanTerminalRestore(term);
            },
            { dataDir, configDir },
          );
        } finally {
          fs.rmSync(root, { recursive: true, force: true });
        }
      }
    },
    45_000,
  );

  test(
    "SQLite persistence across restart: profile-scoped bookmarks/visits and completed *Downloads*",
    async () => {
      const persistRoot = fs.mkdtempSync(path.join(os.tmpdir(), "sunami-sqlite-persist-"));
      const dataDir = path.join(persistRoot, "data");
      const configDir = path.join(persistRoot, "config");
      const dlHome = path.join(persistRoot, "home");
      fs.mkdirSync(path.join(dlHome, "Downloads"), { recursive: true });

      try {
        // Session 1: record default bookmark, download, visit, and separate work bookmark.
        await withSunamiSession(
          "sqlite-persist-1",
          async (session) => {
            const termDef = await session.open(fixtures.url("/page-a"), {
              profile: "ghostty",
              cols: 100,
              rows: 25,
            });
            await termDef.waitForText("PageAlpha", 15_000);
            await termDef.waitForPixel(500, 240, [204, 51, 51], 20, 15_000);

            await termDef.press("m");
            await termDef.waitForText("Bookmark Tags");
            await termDef.type("alphatag");
            await termDef.press("Enter");
            await termDef.waitForText("Bookmarked");

            await termDef.press("o");
            await termDef.waitForText("Open URL");
            await termDef.type(fixtures.url("/download-page"));
            await termDef.press("Enter");
            await termDef.waitForText("Downloads");

            await clickHintByText(termDef, "Fast Download");
            await runCommand(termDef, "list-downloads");
            await termDef.waitForText("test-dl.txt");
            await termDef.waitForText("Completed");
            await termDef.press("q");

            const termWork = await session.open(fixtures.url("/page-c"), {
              profile: "ghostty",
              cols: 100,
              rows: 25,
              args: ["--profile", "work"],
            });
            await termWork.waitForText("[work]", 15_000);
            await termWork.waitForText("PageGamma");

            await termWork.press("m");
            await termWork.waitForText("Bookmark Tags");
            await termWork.type("gammatag");
            await termWork.press("Enter");
            await termWork.waitForText("Bookmarked");

            await termWork.type("ZZ");
            expect((await termWork.waitForExit()).exitCode).toBe(0);

            await termDef.type("ZQ");
            expect((await termDef.waitForExit()).exitCode).toBe(0);
            expect(await session.waitForDaemonExit()).toBe(0);
          },
          { dataDir, configDir, env: { HOME: dlHome } },
        );

        // Session 2: verify persisted bookmarks (profile-scoped), o History visits, and *Downloads*.
        await withSunamiSession(
          "sqlite-persist-2",
          async (session) => {
            const termDef = await session.open(fixtures.url("/page-b"), {
              profile: "ghostty",
              cols: 100,
              rows: 25,
            });
            await termDef.waitForText("PageBeta", 15_000);

            await termDef.type("gm");
            await termDef.waitForText("Open Bookmark");
            await termDef.waitForText("PageAlpha");
            expect((await termDef.screen()).text).not.toContain("PageGamma");
            await termDef.press("Escape");
            await termDef.waitForTextGone("Open Bookmark");

            await termDef.press("o");
            await termDef.waitForText("Open URL");
            await termDef.type("page-a");
            await termDef.waitForText("[History]");
            await termDef.waitForText("PageAlpha");
            await termDef.press("Escape");
            await termDef.waitForTextGone("Open URL");

            await runCommand(termDef, "list-downloads");
            await termDef.waitForText("test-dl.txt");
            await termDef.waitForText("Completed");
            await termDef.press("q");

            const termWork = await session.open(fixtures.url("/page-b"), {
              profile: "ghostty",
              cols: 100,
              rows: 25,
              args: ["--profile", "work"],
            });
            await termWork.waitForText("[work]", 15_000);
            await termWork.type("gm");
            await termWork.waitForText("Open Bookmark");
            await termWork.waitForText("PageGamma");
            expect((await termWork.screen()).text).not.toContain("PageAlpha");
            await termWork.press("Escape");

            await termWork.type("ZZ");
            expect((await termWork.waitForExit()).exitCode).toBe(0);

            await termDef.type("ZQ");
            expect((await termDef.waitForExit()).exitCode).toBe(0);
            expect(await session.waitForDaemonExit()).toBe(0);
          },
          { dataDir, configDir, env: { HOME: dlHome } },
        );
      } finally {
        fs.rmSync(persistRoot, { recursive: true, force: true });
      }
    },
    45_000,
  );
});
