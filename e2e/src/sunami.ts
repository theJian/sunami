import fs from "node:fs";
import net from "node:net";
import os from "node:os";
import path from "node:path";
import { DaemonIpcClient, type DaemonStatusResult } from "./daemon-ipc";
import { TerminalHarness, type VtProfile } from "./harness";

export type TerminalProfileName = "ghostty" | "kitty" | "wezterm";

export const TERMINAL_PROFILES: Record<TerminalProfileName, VtProfile> = {
  ghostty: {
    xtversion: "ghostty 1.3.1",
    allowShm: true,
    allowFile: true,
    allowKittyKeyboard: true,
    allowMousePixels: true,
  },
  kitty: {
    xtversion: "kitty(0.48.1)",
    allowShm: true,
    allowFile: true,
    allowKittyKeyboard: true,
    allowMousePixels: true,
  },
  wezterm: {
    xtversion: "WezTerm 20240203",
    allowShm: false,
    allowFile: false,
    allowKittyKeyboard: false,
    allowMousePixels: false,
  },
};

const SCRUB_ENV_VARS = [
  "TERM_PROGRAM",
  "TERM_PROGRAM_VERSION",
  "TMUX",
  "TMUX_PANE",
  "KITTY_WINDOW_ID",
  "KITTY_PID",
  "KITTY_LISTEN_ON",
  "GHOSTTY_RESOURCES_DIR",
  "GHOSTTY_BIN_DIR",
  "WEZTERM_PANE",
  "SUNAMI_FRAMES",
];

function repoRoot(): string {
  return path.resolve(import.meta.dir, "../..");
}

function resolveBinaries(engineDirOverride?: string): {
  sunami: string;
  sunamid: string;
  engineDir: string;
} {
  const root = repoRoot();
  const sunami = path.join(root, "target/debug/sunami");
  const sunamid = path.join(root, "target/debug/sunamid");
  const engineDir = engineDirOverride ?? path.join(root, "engine");

  for (const [label, p] of [
    ["sunami binary", sunami],
    ["sunamid binary", sunamid],
  ] as const) {
    if (!fs.existsSync(p)) {
      throw new Error(`${label} not found at ${p}. Run: cargo build --workspace`);
    }
  }
  if (!fs.existsSync(path.join(engineDir, "dist/main.js"))) {
    throw new Error(
      `engine/dist/main.js not found under ${engineDir}. Run: bun --cwd engine run build`,
    );
  }
  return { sunami, sunamid, engineDir };
}

function canConnectUnixSocket(sockPath: string): Promise<boolean> {
  return new Promise((resolve) => {
    const client = net.createConnection(sockPath);
    client.once("connect", () => {
      client.end();
      resolve(true);
    });
    client.once("error", () => {
      client.destroy();
      resolve(false);
    });
  });
}

async function waitForDaemonSocket(
  sockPath: string,
  logPath: string,
  daemonProc: Bun.Subprocess<"ignore", number, number>,
  timeoutMs = 12_000,
): Promise<void> {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    if (daemonProc.exitCode !== null) {
      const log = fs.existsSync(logPath) ? fs.readFileSync(logPath, "utf8") : "";
      throw new Error(`sunamid exited early with code ${daemonProc.exitCode}\nlog:\n${log}`);
    }
    if (fs.existsSync(sockPath) && (await canConnectUnixSocket(sockPath))) {
      return;
    }
    await Bun.sleep(50);
  }
  const log = fs.existsSync(logPath) ? fs.readFileSync(logPath, "utf8") : "";
  throw new Error(`sunamid failed to bind ${sockPath} within ${timeoutMs}ms\nlog:\n${log}`);
}

export interface StartOptions {
  engineDir?: string;
  dataDir?: string;
  configDir?: string;
  configToml?: string;
  blocklists?: Record<string, string>;
  userScripts?: Record<string, string>;
  userStyles?: Record<string, string>;
  env?: Record<string, string>;
}

export interface OpenOptions {
  profile?: TerminalProfileName | VtProfile;
  args?: string[];
  cols?: number;
  rows?: number;
  cellW?: number;
  cellH?: number;
  env?: Record<string, string>;
}

export interface CliResult {
  exitCode: number;
  stdout: string;
  stderr: string;
}

export class SunamiSession {
  readonly tempDir: string;
  readonly socketPath: string;
  readonly dataDir: string;
  readonly configDir: string;
  readonly logPath: string;
  readonly #sunamiBin: string;
  readonly #daemonProc: Bun.Subprocess<"ignore", number, number>;
  readonly #logFd: number;
  readonly #terms: TerminalHarness[] = [];

  private constructor(
    tempDir: string,
    socketPath: string,
    dataDir: string,
    configDir: string,
    logPath: string,
    sunamiBin: string,
    daemonProc: Bun.Subprocess<"ignore", number, number>,
    logFd: number,
  ) {
    this.tempDir = tempDir;
    this.socketPath = socketPath;
    this.dataDir = dataDir;
    this.configDir = configDir;
    this.logPath = logPath;
    this.#sunamiBin = sunamiBin;
    this.#daemonProc = daemonProc;
    this.#logFd = logFd;
  }

  static async start(options: StartOptions = {}): Promise<SunamiSession> {
    const { sunami, sunamid, engineDir } = resolveBinaries(options.engineDir);
    const tempDir = fs.mkdtempSync(path.join(os.tmpdir(), "sunami-e2e-"));
    const socketPath = path.join(tempDir, "sunamid.sock");
    const dataDir = options.dataDir ?? path.join(tempDir, "data");
    const configDir = options.configDir ?? path.join(tempDir, "config");
    const logPath = path.join(tempDir, "sunamid.log");

    fs.mkdirSync(dataDir, { recursive: true });
    fs.mkdirSync(configDir, { recursive: true });
    if (options.configToml !== undefined) {
      fs.writeFileSync(path.join(configDir, "config.toml"), options.configToml);
    }
    if (options.blocklists) {
      const dir = path.join(dataDir, "blocklists");
      fs.mkdirSync(dir, { recursive: true });
      for (const [name, content] of Object.entries(options.blocklists)) {
        fs.writeFileSync(path.join(dir, name), content);
      }
    }
    if (options.userScripts) {
      const dir = path.join(configDir, "scripts");
      fs.mkdirSync(dir, { recursive: true });
      for (const [name, content] of Object.entries(options.userScripts)) {
        fs.writeFileSync(path.join(dir, name), content);
      }
    }
    if (options.userStyles) {
      const dir = path.join(configDir, "styles");
      fs.mkdirSync(dir, { recursive: true });
      for (const [name, content] of Object.entries(options.userStyles)) {
        fs.writeFileSync(path.join(dir, name), content);
      }
    }
    const logFd = fs.openSync(logPath, "w");

    const daemonProc = Bun.spawn(
      [sunamid, "--socket", socketPath, "--data-dir", dataDir, "--config-dir", configDir],
      {
        stdin: "ignore",
        stdout: logFd,
        stderr: logFd,
        env: {
          ...process.env,
          SUNAMI_MEMORY_CLIPBOARD: "1",
          ...options.env,
          SUNAMI_ENGINE_DIR: engineDir,
        },
      },
    );

    try {
      await waitForDaemonSocket(socketPath, logPath, daemonProc);
    } catch (err) {
      daemonProc.kill("SIGKILL");
      await daemonProc.exited.catch(() => {});
      fs.closeSync(logFd);
      fs.rmSync(tempDir, { recursive: true, force: true });
      throw err;
    }

    return new SunamiSession(
      tempDir,
      socketPath,
      dataDir,
      configDir,
      logPath,
      sunami,
      daemonProc,
      logFd,
    );
  }

  writeConfig(toml: string): void {
    fs.mkdirSync(this.configDir, { recursive: true });
    fs.writeFileSync(path.join(this.configDir, "config.toml"), toml);
  }

  async runCli(args: string[], timeoutMs = 8000): Promise<CliResult> {
    const proc = Bun.spawn([this.#sunamiBin, "--socket", this.socketPath, ...args], {
      stdin: "ignore",
      stdout: "pipe",
      stderr: "pipe",
      env: {
        ...process.env,
        SUNAMI_MEMORY_CLIPBOARD: "1",
      },
    });
    const exited = await Promise.race([
      proc.exited.then((code) => ({ timedOut: false as const, code })),
      Bun.sleep(timeoutMs).then(() => ({ timedOut: true as const })),
    ]);
    if (exited.timedOut) {
      proc.kill("SIGKILL");
      await proc.exited.catch(() => {});
      throw new Error(`sunami CLI timed out after ${timeoutMs}ms: ${args.join(" ")}`);
    }
    const [stdout, stderr] = await Promise.all([
      new Response(proc.stdout).text(),
      new Response(proc.stderr).text(),
    ]);
    return { exitCode: exited.code, stdout, stderr };
  }

  async open(url: string | string[], options: OpenOptions = {}): Promise<TerminalHarness> {
    const profileSpec = options.profile ?? "ghostty";
    const profile: VtProfile =
      typeof profileSpec === "string" ? TERMINAL_PROFILES[profileSpec] : profileSpec;

    const term = TerminalHarness.launch();
    this.#terms.push(term);

    const argv = [this.#sunamiBin, "--socket", this.socketPath, ...(options.args ?? [])];
    const urlList = Array.isArray(url) ? url : url ? [url] : [];
    argv.push(...urlList);

    await term.spawn({
      argv,
      cols: options.cols ?? 80,
      rows: options.rows ?? 25,
      cellW: options.cellW ?? 10,
      cellH: options.cellH ?? 20,
      envRemove: SCRUB_ENV_VARS,
      env: {
        SUNAMI_DPR: "1",
        ...options.env,
      },
      profile,
    });
    return term;
  }

  async connectIpc(timeoutMs = 6000): Promise<DaemonIpcClient> {
    return DaemonIpcClient.connect(this.socketPath, timeoutMs);
  }

  async daemonStatus(timeoutMs = 6000): Promise<DaemonStatusResult> {
    const ipc = await this.connectIpc(timeoutMs);
    try {
      ipc.send("daemon_status");
      const ev = await ipc.waitForEvent(
        (e) => e.type === "daemon_status_result",
        "daemon_status_result",
        timeoutMs,
      );
      return ev as unknown as DaemonStatusResult;
    } finally {
      ipc.close();
    }
  }

  async waitForDaemonExit(timeoutMs = 6000): Promise<number> {
    if (this.#daemonProc.exitCode !== null) {
      return this.#daemonProc.exitCode;
    }
    const res = await Promise.race([
      this.#daemonProc.exited.then((code) => ({ done: true as const, code })),
      Bun.sleep(timeoutMs).then(() => ({ done: false as const })),
    ]);
    if (!res.done) {
      throw new Error(
        `Timed out waiting ${timeoutMs}ms for sunamid to exit\n--- sunamid.log (tail) ---\n${this.daemonLogTail()}`,
      );
    }
    return res.code;
  }

  daemonLogTail(lines = 80): string {
    if (!fs.existsSync(this.logPath)) return "(no sunamid.log)";
    return fs.readFileSync(this.logPath, "utf8").split("\n").slice(-lines).join("\n");
  }

  async dumpFailureArtifacts(testName: string): Promise<string> {
    const sanitized = testName.toLowerCase().replace(/[^a-z0-9]+/g, "-").replace(/^-|-$/g, "");
    const artifactDir = path.join(repoRoot(), "e2e/artifacts", `${sanitized}-${Date.now()}`);
    fs.mkdirSync(artifactDir, { recursive: true });
    if (fs.existsSync(this.logPath)) {
      fs.copyFileSync(this.logPath, path.join(artifactDir, "sunamid.log"));
    }
    for (let i = 0; i < this.#terms.length; i++) {
      const subDir = this.#terms.length === 1 ? artifactDir : path.join(artifactDir, `term-${i}`);
      await this.#terms[i].dumpArtifacts(subDir).catch(() => {});
    }
    return artifactDir;
  }

  async close(): Promise<void> {
    for (const term of this.#terms) {
      await term.close().catch(() => {});
    }
    if (this.#daemonProc.exitCode === null) {
      this.#daemonProc.kill("SIGTERM");
      const exited = await Promise.race([
        this.#daemonProc.exited.then(() => true),
        Bun.sleep(1500).then(() => false),
      ]);
      if (!exited && this.#daemonProc.exitCode === null) {
        this.#daemonProc.kill("SIGKILL");
        await this.#daemonProc.exited.catch(() => {});
      }
    }
    fs.closeSync(this.#logFd);
    fs.rmSync(this.tempDir, { recursive: true, force: true });
  }
}

export async function withSunamiSession(
  testName: string,
  fn: (session: SunamiSession) => Promise<void>,
  options?: StartOptions,
): Promise<void> {
  const session = await SunamiSession.start(options);
  try {
    await fn(session);
  } catch (err) {
    const artifactDir = await session.dumpFailureArtifacts(testName).catch(() => "(dump failed)");
    const msg = err instanceof Error ? err.message : String(err);
    throw new Error(
      `${msg}\n\nFailure artifacts: ${artifactDir}\n--- sunamid.log (tail) ---\n${session.daemonLogTail()}`,
    );
  } finally {
    await session.close();
  }
}
