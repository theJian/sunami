import net from "node:net";

export interface DaemonStatusResult {
  type: "daemon_status_result";
  pid: number;
  engine_pid: number;
  engine_alive: boolean;
  gpu_osr: boolean;
  recovery_paused: boolean;
  buffers: number;
  live_runtimes: number;
  frames_in_flight: number;
  frame_bytes_in_flight: number;
  frames_deferred: number;
  windows: number;
  ssh_tunnels: number;
}

interface Waiter {
  resolve: (ev: Record<string, unknown>) => void;
  reject: (err: Error) => void;
}

/** Line-delimited JSON IPC client for `sunamid`'s Unix domain socket. */
export class DaemonIpcClient {
  readonly #socket: net.Socket;
  #buffer = "";
  #queue: Record<string, unknown>[] = [];
  #waiters: Waiter[] = [];
  #closed = false;
  #error: Error | null = null;

  private constructor(socket: net.Socket) {
    this.#socket = socket;
    socket.setEncoding("utf8");
    socket.on("data", (chunk: string) => this.#onData(chunk));
    socket.on("error", (err: Error) => this.#onTerminal(err));
    socket.on("close", () => this.#onTerminal(new Error("daemon IPC socket closed")));
  }

  static connect(socketPath: string, timeoutMs = 6000): Promise<DaemonIpcClient> {
    return new Promise((resolve, reject) => {
      const socket = net.createConnection(socketPath);
      const timer = setTimeout(() => {
        socket.destroy();
        reject(new Error(`Timed out connecting to daemon socket ${socketPath} after ${timeoutMs}ms`));
      }, timeoutMs);

      const onError = (err: Error) => {
        clearTimeout(timer);
        socket.destroy();
        reject(err);
      };

      socket.once("error", onError);
      socket.once("connect", () => {
        clearTimeout(timer);
        socket.off("error", onError);
        resolve(new DaemonIpcClient(socket));
      });
    });
  }

  #onData(chunk: string): void {
    this.#buffer += chunk;
    let newlineIdx: number;
    while ((newlineIdx = this.#buffer.indexOf("\n")) >= 0) {
      const line = this.#buffer.slice(0, newlineIdx).trim();
      this.#buffer = this.#buffer.slice(newlineIdx + 1);
      if (!line) continue;

      let ev: Record<string, unknown>;
      try {
        ev = JSON.parse(line) as Record<string, unknown>;
      } catch (err) {
        this.#onTerminal(err instanceof Error ? err : new Error(String(err)));
        return;
      }

      const waiter = this.#waiters.shift();
      if (waiter) {
        waiter.resolve(ev);
      } else {
        this.#queue.push(ev);
      }
    }
  }

  #onTerminal(err: Error): void {
    this.#closed = true;
    if (!this.#error) {
      this.#error = err;
    }
    const waiters = this.#waiters.splice(0);
    for (const waiter of waiters) {
      waiter.reject(this.#error);
    }
  }

  send(type: string, fields: Record<string, unknown> = {}): void {
    if (this.#closed) {
      throw this.#error ?? new Error("daemon IPC socket closed");
    }
    this.#socket.write(`${JSON.stringify({ type, ...fields })}\n`);
  }

  nextEvent(timeoutMs = 8000): Promise<Record<string, unknown>> {
    if (this.#queue.length > 0) {
      return Promise.resolve(this.#queue.shift()!);
    }
    if (this.#closed) {
      return Promise.reject(this.#error ?? new Error("daemon IPC socket closed"));
    }

    return new Promise((resolve, reject) => {
      const waiter: Waiter = {
        resolve: (ev) => {
          clearTimeout(timer);
          resolve(ev);
        },
        reject: (err) => {
          clearTimeout(timer);
          reject(err);
        },
      };
      const timer = setTimeout(() => {
        const idx = this.#waiters.indexOf(waiter);
        if (idx >= 0) {
          this.#waiters.splice(idx, 1);
        }
        reject(new Error(`Timed out after ${timeoutMs}ms waiting for next daemon IPC event`));
      }, timeoutMs);

      this.#waiters.push(waiter);
    });
  }

  async waitForEvent(
    pred: (ev: Record<string, unknown>) => boolean,
    label: string,
    timeoutMs = 8000,
  ): Promise<Record<string, unknown>> {
    const deadline = Date.now() + timeoutMs;
    const seen: Record<string, unknown>[] = [];
    while (true) {
      const remaining = deadline - Date.now();
      if (remaining <= 0) {
        throw new Error(
          `Timed out after ${timeoutMs}ms waiting for IPC event: ${label}\n` +
            `Recent events: ${JSON.stringify(seen)}`,
        );
      }
      let ev: Record<string, unknown>;
      try {
        ev = await this.nextEvent(remaining);
      } catch (err) {
        const msg = err instanceof Error ? err.message : String(err);
        if (msg.startsWith("Timed out")) {
          throw new Error(
            `Timed out after ${timeoutMs}ms waiting for IPC event: ${label}\n` +
              `Recent events: ${JSON.stringify(seen)}`,
          );
        }
        throw err;
      }
      seen.push(ev);
      if (seen.length > 5) {
        seen.shift();
      }
      if (pred(ev)) {
        return ev;
      }
    }
  }

  async request<T = Record<string, unknown>>(
    type: string,
    fields: Record<string, unknown> = {},
    timeoutMs = 6000,
  ): Promise<T> {
    this.send(type, fields);
    return (await this.nextEvent(timeoutMs)) as T;
  }

  close(): void {
    this.#onTerminal(new Error("daemon IPC client closed"));
    this.#socket.destroy();
  }
}
