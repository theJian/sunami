import fs from "node:fs";
import path from "node:path";

export interface VtProfile {
  backgroundReplies?: Array<{ value: string; delayMs?: number } | null>;
  xtversion?: string | null;
  allowShm?: boolean;
  allowFile?: boolean;
  allowTempFile?: string | null;
  storageLimitBytes?: number;
  allowKittyGraphics?: boolean;
  allowKittyKeyboard?: boolean;
  allowMousePixels?: boolean;
}

export interface ModesSnapshot {
  altScreen: boolean;
  cursorVisible: boolean;
  mouseTracking: boolean;
  mouseSgr: boolean;
  mousePixels: boolean;
  pointerShape: string | null;
  pointerWrites: number;
  bracketedPaste: boolean;
  focusEvents: boolean;
  kittyKeyboard: number;
  progress: number | null;
  title: string;
}

export interface ScreenSnapshot {
  cols: number;
  rows: number;
  text: string;
  modes: ModesSnapshot;
}

export interface PlacementInfo {
  imageId: number;
  placementId: number;
  isVirtual: boolean;
  z: number;
  xOffset: number;
  yOffset: number;
  viewportVisible: boolean;
  viewportCol: number;
  viewportRow: number;
  gridCols: number;
  gridRows: number;
  pixelWidth: number;
  pixelHeight: number;
  sourceX: number;
  sourceY: number;
  sourceWidth: number;
  sourceHeight: number;
  imageWidth: number;
  imageHeight: number;
  format: string;
  generation: number;
  pixelHash: string;
}

export interface PixelSample {
  r: number;
  g: number;
  b: number;
  a: number;
  imageId: number;
  placementId: number;
  z: number;
}

export interface ProcessStatus {
  alive: boolean;
  exitCode: number | null;
  signal: number | null;
}

export interface DumpArtifactsResult {
  screenFile: string;
  placementsFile: string;
  pngFiles: string[];
}

export type MousePosition =
  | { xPx: number; yPx: number; col?: never; row?: never }
  | { col: number; row: number; xPx?: never; yPx?: never };

export interface SpawnOptions {
  argv: string[];
  cols?: number;
  rows?: number;
  cellW?: number;
  cellH?: number;
  cwd?: string;
  env?: Record<string, string>;
  envRemove?: string[];
  profile?: VtProfile;
}

interface PendingRequest {
  resolve: (value: unknown) => void;
  reject: (err: Error) => void;
}

const DEFAULT_TIMEOUT_MS = 10_000;
const POLL_INTERVAL_MS = 30;

export function defaultHarnessBinary(): string {
  return path.resolve(import.meta.dir, "../harness/target/debug/sunami-term-harness");
}

function colorMatches(
  sample: PixelSample | null,
  expected: [number, number, number],
  tolerance: number,
): boolean {
  if (!sample) return false;
  return (
    Math.abs(sample.r - expected[0]) <= tolerance &&
    Math.abs(sample.g - expected[1]) <= tolerance &&
    Math.abs(sample.b - expected[2]) <= tolerance &&
    sample.a === 255
  );
}

export class TerminalHarness {
  #proc: Bun.Subprocess<"pipe", "pipe", "pipe">;
  #nextId = 1;
  #pending = new Map<number, PendingRequest>();
  #stderrChunks: string[] = [];
  #closed = false;

  private constructor(proc: Bun.Subprocess<"pipe", "pipe", "pipe">) {
    this.#proc = proc;
    void this.#readStdout();
    void this.#readStderr();
    void proc.exited.then((code) => {
      for (const [id, p] of this.#pending) {
        this.#pending.delete(id);
        p.reject(new Error(`harness exited (code=${code}) while request pending\nstderr:\n${this.#stderrChunks.join("")}`));
      }
    });
  }

  static launch(binaryPath = defaultHarnessBinary()): TerminalHarness {
    if (!fs.existsSync(binaryPath)) {
      throw new Error(
        `sunami-term-harness binary not found at ${binaryPath}. Run: cargo build --manifest-path e2e/harness/Cargo.toml`,
      );
    }
    const proc = Bun.spawn([binaryPath], {
      stdin: "pipe",
      stdout: "pipe",
      stderr: "pipe",
    });
    return new TerminalHarness(proc);
  }

  async #readStdout(): Promise<void> {
    const reader = this.#proc.stdout.getReader();
    const decoder = new TextDecoder();
    let buffer = "";
    try {
      while (true) {
        const { done, value } = await reader.read();
        if (done) break;
        buffer += decoder.decode(value, { stream: true });
        let newlineIdx: number;
        while ((newlineIdx = buffer.indexOf("\n")) >= 0) {
          const line = buffer.slice(0, newlineIdx).trim();
          buffer = buffer.slice(newlineIdx + 1);
          if (!line) continue;
          const msg = JSON.parse(line) as {
            id: number;
            ok: boolean;
            result?: unknown;
            error?: string;
          };
          const req = this.#pending.get(msg.id);
          if (!req) continue;
          this.#pending.delete(msg.id);
          if (msg.ok) {
            req.resolve(msg.result);
          } else {
            req.reject(new Error(msg.error ?? "harness command failed"));
          }
        }
      }
    } catch (err) {
      for (const [id, req] of this.#pending) {
        this.#pending.delete(id);
        req.reject(err instanceof Error ? err : new Error(String(err)));
      }
    }
  }

  async #readStderr(): Promise<void> {
    const reader = this.#proc.stderr.getReader();
    const decoder = new TextDecoder();
    try {
      while (true) {
        const { done, value } = await reader.read();
        if (done) break;
        this.#stderrChunks.push(decoder.decode(value, { stream: true }));
      }
    } catch {
      // ignore stream closure
    }
  }

  async #call<T>(cmd: string, payload: Record<string, unknown> = {}): Promise<T> {
    if (this.#closed) {
      throw new Error(`harness is closed (cannot send ${cmd})`);
    }
    const id = this.#nextId++;
    const reqLine = `${JSON.stringify({ id, cmd, ...payload })}\n`;
    const promise = new Promise<T>((resolve, reject) => {
      this.#pending.set(id, {
        resolve: resolve as (v: unknown) => void,
        reject,
      });
    });
    this.#proc.stdin.write(reqLine);
    await this.#proc.stdin.flush();
    return promise;
  }

  async spawn(options: SpawnOptions): Promise<{ pid: number }> {
    return this.#call("spawn", {
      argv: options.argv,
      cols: options.cols ?? 80,
      rows: options.rows ?? 25,
      cellW: options.cellW ?? 10,
      cellH: options.cellH ?? 20,
      cwd: options.cwd ?? null,
      env: options.env ?? {},
      envRemove: options.envRemove ?? [],
      profile: options.profile ?? {},
    });
  }

  async press(key: string): Promise<void> {
    await this.#call("press", { key });
  }

  async type(text: string): Promise<void> {
    await this.#call("type", { text });
  }

  async paste(text: string): Promise<void> {
    await this.#call("paste", { text });
  }

  async waitForMouseCapture(expectPixels = true): Promise<void> {
    await this.waitFor(async () => {
      const { text, modes } = await this.screen();
      return text.includes("[M]") && modes.mouseTracking &&
        (expectPixels ? modes.mousePixels : modes.mouseSgr && !modes.mousePixels);
    }, expectPixels ? "pixel mouse capture" : "cell mouse capture");
  }

  async mouse(
    action: "down" | "up" | "move" | "click",
    pos: MousePosition,
    button?: "left" | "middle" | "right",
    mods: string[] = [],
  ): Promise<void> {
    await this.#call("mouse", { action, button, mods, ...pos });
  }

  async mouseClick(
    pos: MousePosition,
    button: "left" | "middle" | "right" = "left",
  ): Promise<void> {
    await this.mouse("click", pos, button);
  }

  async mouseWheel(
    direction: "up" | "down",
    steps: number,
    pos: MousePosition,
    mods: string[] = [],
  ): Promise<void> {
    await this.#call("mouse", {
      action: "wheel",
      button: direction === "up" ? "wheel_up" : "wheel_down",
      steps,
      mods,
      ...pos,
    });
  }

  async resize(cols: number, rows: number, cellW?: number, cellH?: number): Promise<void> {
    await this.#call("resize", {
      cols,
      rows,
      ...(cellW !== undefined ? { cellW } : {}),
      ...(cellH !== undefined ? { cellH } : {}),
    });
  }

  async screen(): Promise<ScreenSnapshot> {
    return this.#call("screen");
  }

  async placements(): Promise<PlacementInfo[]> {
    return this.#call("placements");
  }

  async pixelAt(xPx: number, yPx: number): Promise<PixelSample | null> {
    return this.#call("pixel_at", { xPx, yPx });
  }

  async status(): Promise<ProcessStatus> {
    return this.#call("status");
  }

  async osc52(): Promise<string[]> {
    return this.#call("osc52");
  }

  async signal(sig: "SIGINT" | "SIGTERM" | "SIGHUP" | "SIGSTOP" | "SIGCONT"): Promise<void> {
    await this.#call("signal", { signal: sig });
  }

  async dumpArtifacts(dir: string): Promise<DumpArtifactsResult> {
    return this.#call("dump_artifacts", { dir });
  }

  async close(timeoutMs = 3000): Promise<{ exitCode: number | null; signal: number | null }> {
    if (this.#closed) {
      return { exitCode: null, signal: null };
    }
    try {
      const res = await this.#call<{ exitCode: number | null; signal: number | null }>("close", {
        timeoutMs,
      });
      this.#closed = true;
      this.#proc.stdin.end();
      await this.#proc.exited;
      return res;
    } catch {
      this.#closed = true;
      this.#proc.kill();
      await this.#proc.exited;
      return { exitCode: null, signal: null };
    }
  }

  async waitFor<T>(
    check: () => Promise<T | false | null | undefined>,
    label: string,
    timeoutMs = DEFAULT_TIMEOUT_MS,
    pollIntervalMs = POLL_INTERVAL_MS,
  ): Promise<T> {
    const deadline = Date.now() + timeoutMs;
    while (Date.now() < deadline) {
      const value = await check();
      if (value) return value;
      await Bun.sleep(pollIntervalMs);
    }
    const snap = await this.screen().catch(() => null);
    const placements = await this.placements().catch(() => []);
    throw new Error(
      `Timed out after ${timeoutMs}ms waiting for: ${label}\n` +
        `--- Screen text ---\n${snap?.text ?? "(unavailable)"}\n` +
        `--- Modes ---\n${snap ? JSON.stringify(snap.modes) : "(unavailable)"}\n` +
        `--- Placements (${placements.length}) ---\n${JSON.stringify(placements)}`,
    );
  }

  async waitForText(
    pattern: string | RegExp,
    timeoutMs = DEFAULT_TIMEOUT_MS,
    pollIntervalMs = POLL_INTERVAL_MS,
  ): Promise<ScreenSnapshot> {
    return this.waitFor(
      async () => {
        const snap = await this.screen();
        const matched =
          typeof pattern === "string" ? snap.text.includes(pattern) : pattern.test(snap.text);
        return matched ? snap : false;
      },
      `screen text ${String(pattern)}`,
      timeoutMs,
      pollIntervalMs,
    );
  }

  async waitForTextGone(
    pattern: string | RegExp,
    timeoutMs = DEFAULT_TIMEOUT_MS,
    pollIntervalMs = POLL_INTERVAL_MS,
  ): Promise<ScreenSnapshot> {
    return this.waitFor(
      async () => {
        const snap = await this.screen();
        const matched =
          typeof pattern === "string" ? snap.text.includes(pattern) : pattern.test(snap.text);
        return !matched ? snap : false;
      },
      `screen text gone ${String(pattern)}`,
      timeoutMs,
      pollIntervalMs,
    );
  }

  async waitForPixel(
    xPx: number,
    yPx: number,
    rgb: [number, number, number],
    tolerance = 20,
    timeoutMs = DEFAULT_TIMEOUT_MS,
    pollIntervalMs = POLL_INTERVAL_MS,
  ): Promise<PixelSample> {
    let lastSample: PixelSample | null = null;
    try {
      return await this.waitFor(
        async () => {
          const sample = await this.pixelAt(xPx, yPx);
          lastSample = sample;
          return colorMatches(sample, rgb, tolerance) ? sample : false;
        },
        `pixel at (${xPx}, ${yPx}) ~= rgb(${rgb.join(",")}) ±${tolerance}`,
        timeoutMs,
        pollIntervalMs,
      );
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err);
      throw new Error(`${msg}\nLast sample at (${xPx}, ${yPx}): ${JSON.stringify(lastSample)}`);
    }
  }

  async waitForPlacement(
    pred: (placements: PlacementInfo[]) => boolean,
    label: string,
    timeoutMs = DEFAULT_TIMEOUT_MS,
    pollIntervalMs = POLL_INTERVAL_MS,
  ): Promise<PlacementInfo[]> {
    return this.waitFor(
      async () => {
        const ps = await this.placements();
        return pred(ps) ? ps : false;
      },
      label,
      timeoutMs,
      pollIntervalMs,
    );
  }

  async waitForExit(
    timeoutMs = DEFAULT_TIMEOUT_MS,
    pollIntervalMs = POLL_INTERVAL_MS,
  ): Promise<ProcessStatus> {
    return this.waitFor(
      async () => {
        const st = await this.status();
        return !st.alive ? st : false;
      },
      "process exit",
      timeoutMs,
      pollIntervalMs,
    );
  }
}
