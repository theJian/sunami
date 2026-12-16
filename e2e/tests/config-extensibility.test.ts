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

describe("config extensibility E2E", () => {
  test(
    "UserScripts (@match/@include, document-start/end), UserStyles pixels, and reload-config",
    async () => {
      await withSunamiSession(
        "config-userscripts-styles-reload",
        async (session) => {
          const term = await session.open(fixtures.url("/us-target"), {
            profile: "ghostty",
            cols: 100,
            rows: 25,
          });
          await term.waitForText("checked:start:start,end", 15_000);
          expect((await term.screen()).text).toContain("/us-target#top");
          await term.waitForPixel(400, 240, [17, 170, 136], 20, 15_000);

          // Non-matching URL must not execute us-target UserScripts, while UserStyle still applies.
          await term.press("o");
          await term.waitForText("Open URL");
          await term.type(fixtures.url("/us-other"));
          await term.press("Enter");
          await term.waitForText("UsOther");
          await term.waitForPixel(400, 240, [17, 170, 136], 20);
          const otherText = (await term.screen()).text;
          expect(otherText).not.toContain("us:start");

          // Write a new matching UserScript and update the UserStyle, then run :reload-config.
          fs.writeFileSync(
            path.join(session.configDir, "scripts", "03-reloaded.user.js"),
            [
              "// ==UserScript==",
              "// @match */us-other*",
              "// @run-at document-end",
              "// ==/UserScript==",
              'document.title = "reloaded:ok";',
            ].join("\n"),
          );
          fs.writeFileSync(
            path.join(session.configDir, "styles", "01-bg.css"),
            "html, body { background: #cc6622 !important; }\n",
          );

          await runCommand(term, "reload-config");
          await term.waitForText("Reloaded config.toml");

          await term.press("r");
          await term.waitForText("reloaded:ok", 10_000);
          await term.waitForPixel(400, 240, [204, 102, 34], 20, 10_000);

          await term.type("ZQ");
          expect((await term.waitForExit()).exitCode).toBe(0);
          expect(await session.waitForDaemonExit()).toBe(0);
          await expectCleanTerminalRestore(term);
        },
        {
          userScripts: {
            "01-start.user.js": [
              "// ==UserScript==",
              "// @match */us-target*",
              "// @run-at document-start",
              "// ==/UserScript==",
              'window.__us = (window.__us || []); window.__us.push("start"); document.title = "us:" + window.__us.join(",");',
            ].join("\n"),
            "02-end.user.js": [
              "// ==UserScript==",
              "// @include */us-target*",
              "// @run-at document-end",
              "// ==/UserScript==",
              'window.__us = (window.__us || []); window.__us.push("end"); document.title = "us:" + window.__us.join(",");',
            ].join("\n"),
          },
          userStyles: {
            "01-bg.css": "html, body { background: #11aa88 !important; }\n",
          },
        },
      );
    },
    30_000,
  );

  test("no-script URL policy applies on the first response after a page navigation and redirect", async () => {
    fixtures.clearRequests();
    await withSunamiSession("config-first-response", async session => {
      const term = await session.open(fixtures.url("/policy-hop"), { cols: 100 });
      await term.waitForText("BlockedFirst", 10_000);
      await term.waitForText("ns");
      expect((await term.screen()).text).not.toContain("RanInline");
      expect(fixtures.requests()).toContain("/policy-redirect");
      expect(fixtures.requests()).not.toContain("/forbidden.js");
      await term.type("ZQ");
      expect(await session.waitForDaemonExit()).toBe(0);
    }, {
      configToml: '[[auto_mode]]\nmatch = "*/policy-blocked"\nenable = ["no-script-mode"]',
    });
  }, 20_000);

  test(
    "[search_engines] alias/default/homepage and [profiles.<name>].default_modes overrides",
    async () => {
      const cfg = [
        "[general]",
        `homepage = "${fixtures.url("/homepage")}"`,
        "",
        "[search_engines]",
        'default = "def"',
        `def = "${fixtures.url("/search?engine=def&q={}")}"`,
        `fx = "${fixtures.url("/search?engine=fx&q={}")}"`,
        "",
        "[modes]",
        'defaults = ["blocker-mode"]',
        "",
        "[profiles.work]",
        'default_modes = ["dark-mode"]',
        "",
      ].join("\n");

      await withSunamiSession(
        "config-search-profile-modes",
        async (session) => {
          const term = await session.open([], { profile: "ghostty", cols: 100, rows: 25 });
          await term.waitForText("CustomHome", 15_000);
          await term.waitForPixel(400, 240, [34, 102, 136], 20, 15_000);
          const defScreen = (await term.screen()).text;
          expect(defScreen).toMatch(/\[[^\]]*\bblk\b[^\]]*\]/);
          expect(defScreen).not.toMatch(/\[[^\]]*\bdrk\b[^\]]*\]/);

          // Search shortcut alias `fx hello world`
          await term.press("o");
          await term.waitForText("Open URL");
          await term.type("fx hello world");
          await term.press("Enter");
          await term.waitForText("search:fx:hello world", 10_000);

          // Fallback default engine on plain query
          await term.press("o");
          await term.waitForText("Open URL");
          await term.type("plain query");
          await term.press("Enter");
          await term.waitForText("search:def:plain query", 10_000);

          // Empty URL resolves to general.homepage
          const emptyRes = await session.runCli(["cmd", "set-url", ""]);
          expect(emptyRes.exitCode).toBe(0);
          await term.waitForText("CustomHome", 10_000);
          await term.waitForPixel(400, 240, [34, 102, 136], 20);

          // Profile-specific default_modes overrides global [modes].defaults
          const termWork = await session.open(fixtures.url("/page-a"), {
            profile: "ghostty",
            cols: 100,
            rows: 25,
            args: ["--profile", "work"],
          });
          await termWork.waitForText("PageAlpha", 15_000);
          await termWork.waitForText("[work]");
          const workScreen = (await termWork.screen()).text;
          expect(workScreen).toMatch(/\[[^\]]*\bdrk\b[^\]]*\]/);
          expect(workScreen).not.toMatch(/\[[^\]]*\bblk\b[^\]]*\]/);

          await termWork.type("ZQ");
          expect((await termWork.waitForExit()).exitCode).toBe(0);
          expect((await term.waitForExit()).exitCode).toBe(0);
          expect(await session.waitForDaemonExit()).toBe(0);
          await expectCleanTerminalRestore(termWork);
          await expectCleanTerminalRestore(term);
        },
        { configToml: cfg },
      );
    },
    35_000,
  );

  test(
    "auto_mode regex=true with disable=[blocker-mode] applies/reverts while manual toggle survives reload",
    async () => {
      const cfg = [
        "[modes]",
        'defaults = ["blocker-mode"]',
        "",
        "[[auto_mode]]",
        'match = "/auto-regex/[0-9]+$"',
        "regex = true",
        'disable = ["blocker-mode"]',
        "",
      ].join("\n");

      await withSunamiSession(
        "config-auto-mode-regex",
        async (session) => {
          const term = await session.open(fixtures.url("/modes"), {
            profile: "ghostty",
            cols: 100,
            rows: 25,
          });
          await term.waitForText("script:inline", 15_000);
          expect((await term.screen()).text).toMatch(/\[[^\]]*\bblk\b[^\]]*\]/);

          // Navigating to /auto-regex/123 triggers regex auto_mode disabling blocker-mode.
          await term.press("o");
          await term.waitForText("Open URL");
          await term.type(fixtures.url("/auto-regex/123"));
          await term.press("Enter");
          await term.waitForTextGone("Open URL");
          await term.waitFor(async () => {
            const s = await term.screen();
            return s.text.includes("AutoRegexPage") || s.text.includes("script:ad-loaded")
              ? !/\[[^\]]*\bblk\b[^\]]*\]/.test(s.text) && s
              : false;
          }, "blocker-mode disabled by regex auto_mode");

          // The first document's resources must already see the URL override.
          await term.waitForText("script:ad-loaded", 10_000);
          expect((await term.screen()).text).not.toMatch(/\[[^\]]*\bblk\b[^\]]*\]/);

          // Manually toggle dark-mode on and reload: manual dark-mode and auto-disabled blk both persist.
          await runCommand(term, "toggle-dark-mode");
          await term.waitForTextGone("Execute Command");
          await term.waitFor(async () => {
            const s = await term.screen();
            return /\[[^\]]*\bdrk\b[^\]]*\]/.test(s.text) ? s : false;
          }, "dark-mode enabled");

          fixtures.clearRequests();
          await term.press("r");
          await term.waitFor(
            async () => fixtures.requests().includes("/auto-regex/123"),
            "post-dark-mode reload request observed",
          );
          await term.waitForText("script:ad-loaded", 10_000);
          const reloadedText = (await term.screen()).text;
          expect(reloadedText).toMatch(/\[[^\]]*\bdrk\b[^\]]*\]/);
          expect(reloadedText).not.toMatch(/\[[^\]]*\bblk\b[^\]]*\]/);

          // Navigating back to non-matching /modes reverts blocker-mode back ON while keeping manual dark-mode.
          await term.press("o");
          await term.waitForText("Open URL");
          await term.type(fixtures.url("/modes"));
          await term.press("Enter");
          await term.waitForTextGone("Open URL");
          await term.waitForText("script:inline", 10_000);
          await term.waitFor(async () => {
            const s = await term.screen();
            return /\[[^\]]*\bblk\b[^\]]*\]/.test(s.text) &&
              /\[[^\]]*\bdrk\b[^\]]*\]/.test(s.text)
              ? s
              : false;
          }, "blocker-mode reverted ON while keeping dark-mode");

          await term.type("ZQ");
          expect((await term.waitForExit()).exitCode).toBe(0);
          expect(await session.waitForDaemonExit()).toBe(0);
          await expectCleanTerminalRestore(term);
        },
        {
          configToml: cfg,
          blocklists: { "easylist.txt": "ad-banner.js\n" },
        },
      );
    },
    35_000,
  );

  test(
    "general.user_agent customizes HTTP and navigator User-Agent and reverts to default after reload-config",
    async () => {
      await withSunamiSession(
        "config-custom-user-agent",
        async (session) => {
          const term = await session.open(fixtures.url("/ua-check"), {
            profile: "ghostty",
            cols: 120,
            rows: 25,
          });
          await term.waitForText("ua:same=true:SunamiCustomUA/1.0", 15_000);

          session.writeConfig("[general]\n");
          await runCommand(term, "reload-config");
          await term.waitForText("Reloaded config.toml");

          await term.press("O");
          await term.waitForText("Open URL (New Buffer)");
          await term.type(fixtures.url("/ua-check"));
          await term.press("Enter");
          await term.waitForText("ua:default=true", 15_000);

          await term.type("ZQ");
          expect((await term.waitForExit()).exitCode).toBe(0);
          expect(await session.waitForDaemonExit()).toBe(0);
          await expectCleanTerminalRestore(term);
        },
        {
          configToml: '[general]\nuser_agent = "SunamiCustomUA/1.0"\n',
        },
      );
    },
    35_000,
  );
});
