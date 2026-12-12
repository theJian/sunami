import { Database } from "bun:sqlite";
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

interface PermissionRow {
  profile_id: string;
  origin: string;
  embedder: string;
  permission: string;
  decision: string;
}

function readPermissionRows(dbPath: string): PermissionRow[] {
  const db = new Database(dbPath, { readonly: true });
  try {
    return db
      .query(
        "SELECT profile_id, origin, embedder, permission, decision FROM permissions ORDER BY profile_id, origin, embedder, permission",
      )
      .all() as PermissionRow[];
  } finally {
    db.close();
  }
}

async function expectCleanTerminalRestore(term: TerminalHarness): Promise<void> {
  const after = await term.screen();
  expect(after.modes.altScreen).toBe(false);
  expect(after.modes.mouseTracking).toBe(false);
  expect(after.modes.kittyKeyboard).toBe(0);
  expect(after.modes.cursorVisible).toBe(true);
}

describe("permissions lifecycle and isolation E2E", () => {
  test(
    "Allow Once, Deny, Allow/Deny Always SQLite persistence, profile isolation, and Private non-persistence",
    async () => {
      const persistRoot = fs.mkdtempSync(path.join(os.tmpdir(), "sunami-perm-e2e-"));
      const dataDir = path.join(persistRoot, "data");
      const configDir = path.join(persistRoot, "config");
      const dbPath = path.join(dataDir, "sunami.db");

      try {
        await withSunamiSession(
          "permissions-session-1",
          async (session) => {
            const term = await session.open(fixtures.url("/perm-geo?auto=1"), {
              profile: "ghostty",
              cols: 100,
              rows: 25,
            });

            // 1. Allow Once -> resolves geo without persisting to SQLite; reload re-prompts.
            await term.waitForText("Permission Request", 15_000);
            await term.waitForText(fixtures.baseUrl);
            await term.press("Enter");
            await term.waitForTextGone("Permission Request", 10_000);
            await term.waitForText(/geo:(ok|err:\d+)/, 10_000);
            expect(readPermissionRows(dbPath)).toEqual([]);

            // 2. Reload -> Deny -> geo:err:1 without persisting to SQLite; reload re-prompts.
            await term.press("r");
            await term.waitForText("Permission Request", 10_000);
            await term.type("Deny");
            await term.press("Enter");
            await term.waitForTextGone("Permission Request", 10_000);
            await term.waitForText("geo:err:1", 10_000);
            expect(readPermissionRows(dbPath)).toEqual([]);

            // 3. Reload -> Allow Always -> persists allow in SQLite; reload auto-grants without prompt.
            await term.press("r");
            await term.waitForText("Permission Request", 10_000);
            await term.press("Down");
            await term.press("Enter");
            await term.waitForTextGone("Permission Request", 10_000);
            await term.waitForText(/geo:(ok|err:\d+)/, 10_000);
            expect(readPermissionRows(dbPath)).toEqual([
              {
                profile_id: "default",
                origin: fixtures.baseUrl,
                embedder: fixtures.baseUrl,
                permission: "geolocation",
                decision: "allow",
              },
            ]);

            await term.press("r");
            await term.waitForText(/geo:(ok|err:\d+)/, 10_000);
            expect((await term.screen()).text).not.toContain("Permission Request");

            // 4. Separate profile ('work') does not inherit default grant; M-o Deny Always persists deny.
            const termWork = await session.open(fixtures.url("/perm-geo?auto=1"), {
              profile: "ghostty",
              cols: 100,
              rows: 25,
              args: ["--profile", "work"],
            });
            await termWork.waitForText("[work]", 15_000);
            await termWork.waitForText("Permission Request", 10_000);
            await termWork.press("alt+o");
            await termWork.waitForText("Deny Always", 10_000);
            await termWork.press("Down");
            await termWork.press("Enter");
            await termWork.waitForTextGone("Permission Request", 10_000);
            await termWork.waitForText("geo:err:1", 10_000);

            expect(readPermissionRows(dbPath)).toEqual([
              {
                profile_id: "default",
                origin: fixtures.baseUrl,
                embedder: fixtures.baseUrl,
                permission: "geolocation",
                decision: "allow",
              },
              {
                profile_id: "work",
                origin: fixtures.baseUrl,
                embedder: fixtures.baseUrl,
                permission: "geolocation",
                decision: "deny",
              },
            ]);

            await termWork.press("r");
            await termWork.waitForText("geo:err:1", 10_000);
            expect((await termWork.screen()).text).not.toContain("Permission Request");

            await termWork.type("ZZ");
            expect((await termWork.waitForExit()).exitCode).toBe(0);
            await expectCleanTerminalRestore(termWork);

            // 5. Private buffer prompts and writes zero SQLite permissions rows even when Allow Always chosen.
            await term.press(":");
            await term.waitForText("Execute Command");
            await term.type("new-private-buffer");
            await term.press("Enter");
            await term.waitForText("[PRIVATE]");

            await term.press("o");
            await term.waitForText("Open URL");
            await term.type(fixtures.url("/perm-geo?auto=1"));
            await term.press("Enter");
            await term.waitForText("Permission Request", 10_000);
            await term.press("Down");
            await term.press("Enter");
            await term.waitForTextGone("Permission Request", 10_000);
            await term.waitForText(/geo:(ok|err:\d+)/, 10_000);

            expect(readPermissionRows(dbPath)).toHaveLength(2);

            await term.type("ZQ");
            expect((await term.waitForExit()).exitCode).toBe(0);
            expect(await session.waitForDaemonExit()).toBe(0);
            await expectCleanTerminalRestore(term);
          },
          { dataDir, configDir },
        );

        // Session 2: persisted allow (default) and deny (work) survive daemon restart.
        await withSunamiSession(
          "permissions-session-2-restart",
          async (session) => {
            const termDef = await session.open(fixtures.url("/perm-geo?auto=1"), {
              profile: "ghostty",
              cols: 100,
              rows: 25,
            });
            await termDef.waitForText("[default]", 15_000);
            await termDef.waitForText(/geo:(ok|err:\d+)/, 10_000);
            expect((await termDef.screen()).text).not.toContain("Permission Request");

            const termWork = await session.open(fixtures.url("/perm-geo?auto=1"), {
              profile: "ghostty",
              cols: 100,
              rows: 25,
              args: ["--profile", "work"],
            });
            await termWork.waitForText("[work]", 15_000);
            await termWork.waitForText("geo:err:1", 10_000);
            expect((await termWork.screen()).text).not.toContain("Permission Request");

            await termWork.type("ZZ");
            expect((await termWork.waitForExit()).exitCode).toBe(0);
            await expectCleanTerminalRestore(termWork);

            await termDef.type("ZQ");
            expect((await termDef.waitForExit()).exitCode).toBe(0);
            expect(await session.waitForDaemonExit()).toBe(0);
            await expectCleanTerminalRestore(termDef);
          },
          { dataDir, configDir },
        );
      } finally {
        fs.rmSync(persistRoot, { recursive: true, force: true });
      }
    },
    45_000,
  );

  test(
    "cross-origin iframe scopes persisted permission rows by (origin, embedder)",
    async () => {
      const fixtures2 = startFixtureServer();
      try {
        await withSunamiSession("permissions-cross-origin-iframe", async (session) => {
          const childUrl = fixtures2.url("/perm-geo?auto=1");
          const embedderPage = `${fixtures.url("/perm-iframe")}?src=${encodeURIComponent(childUrl)}`;
          const term = await session.open(embedderPage, {
            profile: "ghostty",
            cols: 120,
            rows: 25,
          });

          await term.waitForText("Permission Request", 15_000);
          await term.waitForText(fixtures2.baseUrl);
          await term.waitForText(fixtures.baseUrl);

          // Select Allow Always -> persists (origin=fixtures2.baseUrl, embedder=fixtures.baseUrl).
          await term.press("Down");
          await term.press("Enter");
          await term.waitForTextGone("Permission Request", 10_000);
          await term.waitForText(/iframe:geo:(ok|err:\d+)/, 10_000);

          const rows = readPermissionRows(path.join(session.dataDir, "sunami.db"));
          expect(rows).toEqual([
            {
              profile_id: "default",
              origin: fixtures2.baseUrl,
              embedder: fixtures.baseUrl,
              permission: "geolocation",
              decision: "allow",
            },
          ]);

          // Navigating top-level to fixtures2 has different embedder -> must re-prompt.
          await term.press("o");
          await term.waitForText("Open URL");
          await term.type(childUrl);
          await term.press("Enter");
          await term.waitForText("Permission Request", 10_000);

          await term.type("Deny");
          await term.press("Enter");
          await term.waitForTextGone("Permission Request", 10_000);
          await term.waitForText("geo:err:1", 10_000);

          await term.type("ZQ");
          expect((await term.waitForExit()).exitCode).toBe(0);
          expect(await session.waitForDaemonExit()).toBe(0);
          await expectCleanTerminalRestore(term);
        });
      } finally {
        fixtures2.close();
      }
    },
    35_000,
  );
});
