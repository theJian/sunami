import { webContents } from "electron";

export interface DevToolsTargetInfo {
  id: string;
  title: string;
  url: string;
  type: string;
  webSocketDebuggerUrl?: string;
  devtoolsFrontendUrl?: string;
}

interface PendingRpc {
  resolve: (val: unknown) => void;
  reject: (err: Error) => void;
}

export type FrameMouse = (event: Electron.MouseInputEvent) => void;

// Native macOS menus aren't painted into the offscreen surface. Let Chromium
// render dropdowns in the document's top layer, leaving list boxes alone.
const SELECT_PICKER = {
  worldName: "sunami-select",
  runImmediately: true,
  source: `(() => {
    const sheet = new CSSStyleSheet();
    sheet.replaceSync(\`
      select:not([multiple]):is(:not([size]), [size="0"], [size="1"]) {
        &, &::picker(select) { appearance: base-select !important }
      }
    \`);
    document.adoptedStyleSheets.push(sheet);
  })()`,
};

interface AttachedTargetSession {
  frameSessions: Map<string, string>;
  targetId: string;
  sessionId: string;
  bufferId: number;
  runtimeGen: number;
  cancelDialog?: () => void;
}

export interface CdpDialogEvent {
  reqId: number;
  bufferId: number;
  runtimeGen: number;
  kind: "alert" | "confirm" | "prompt" | "before_unload";
  message: string;
  defaultText: string | null;
}

export interface CdpFileChooserEvent {
  reqId: number;
  bufferId: number;
  runtimeGen: number;
  multiple: boolean;
}

/**
 * Browser-level loopback CDP client allowing FileChooser and JS Dialog interception
 * without locking Electron's single-client `webContents.debugger` API (preserving
 * concurrent in-pane DevTools inspection).
 */
export class CdpBridge {
  private ws: WebSocket | null = null;
  private connecting?: Promise<void>;
  private rpcId = 1;
  private pending = new Map<number, PendingRpc>();
  private targetsBySession = new Map<string, AttachedTargetSession>();
  private sessionByBuffer = new Map<number, string>();
  private openDialogSessions = new Map<number, string>(); // reqId -> sessionId
  private openFileChoosers = new Map<
    number,
    { sessionId: string; backendNodeId?: number }
  >();
  private nextReqId = 100_000;

  constructor(
    private readonly debugPort: number,
    private readonly onDialog: (evt: CdpDialogEvent) => void,
    private readonly onFileChooser: (evt: CdpFileChooserEvent) => void
  ) {}

  async connect(): Promise<void> {
    if (this.ws && this.ws.readyState === WebSocket.OPEN) return;
    this.connecting ??= this.openSocket().finally(() => { this.connecting = undefined; });
    await this.connecting;
  }

  private async openSocket(): Promise<void> {
    const res = await fetch(`http://127.0.0.1:${this.debugPort}/json/version`);
    const info = (await res.json()) as { webSocketDebuggerUrl?: string };
    if (!info.webSocketDebuggerUrl) {
      throw new Error("missing webSocketDebuggerUrl in /json/version");
    }

    await new Promise<void>((resolve, reject) => {
      const ws = new WebSocket(info.webSocketDebuggerUrl!);
      ws.addEventListener("open", () => {
        this.ws = ws;
        resolve();
      });
      ws.addEventListener("error", (err) => {
        reject(new Error(`CDP browser WS error: ${String(err)}`));
      });
      ws.addEventListener("message", (msg) => {
        this.handleMessage(String(msg.data));
      });
      ws.addEventListener("close", () => {
        this.ws = null;
        for (const target of this.targetsBySession.values()) target.cancelDialog?.();
        this.openDialogSessions.clear();
        for (const p of this.pending.values()) {
          p.reject(new Error("CDP browser socket closed"));
        }
        this.pending.clear();
      });
    });
  }

  async listPageTargets(): Promise<DevToolsTargetInfo[]> {
    const res = await fetch(`http://127.0.0.1:${this.debugPort}/json/list`);
    const items = (await res.json()) as DevToolsTargetInfo[];
    return items.filter((t) => t.type === "page");
  }

  async attachedPageTargets() {
    const pages = await this.listPageTargets();
    const owners = new Map([...this.targetsBySession.values()].map(s => [s.targetId, s]));
    return pages.flatMap(page => {
      const owner = owners.get(page.id);
      return owner ? [{ ...page, buffer_id: owner.bufferId, runtime_gen: owner.runtimeGen }] : [];
    });
  }

  hasSession(bufferId: number): boolean {
    return this.sessionByBuffer.has(bufferId);
  }

  // Offscreen Electron delivers sendInputEvent to the main renderer even
  // when a different renderer owns the iframe under the pointer.
  frameMouseAt(bufferId: number, x: number, y: number): Promise<FrameMouse | undefined> | undefined {
    const session = this.sessionByBuffer.get(bufferId);
    const page = session && this.targetsBySession.get(session);
    if (!page || !page.frameSessions.size) return;
    return this.hitTestFrame(page, x, y);
  }

  private async hitTestFrame(page: AttachedTargetSession, x: number, y: number): Promise<FrameMouse | undefined> {
    const { sessionId, frameSessions } = page;
    const { backendNodeId } = await this.send("DOM.getNodeForLocation", { x, y }, sessionId) as { backendNodeId: number };
    const { node } = await this.send("DOM.describeNode", { backendNodeId }, sessionId) as { node: { frameId?: string } };
    const frameId = node.frameId;
    const frame = frameId && frameSessions.get(frameId);
    if (!frame) return;
    const { model } = await this.send("DOM.getBoxModel", { backendNodeId }, sessionId) as { model: { content: number[] } };
    const [left, top] = model.content;
    return event => {
      const mods = event.modifiers ?? [];
      const modifiers = (mods.includes("alt") ? 1 : 0) | (mods.includes("control") ? 2 : 0)
        | (mods.includes("meta") ? 4 : 0) | (mods.includes("shift") ? 8 : 0);
      const buttons = (mods.includes("leftbuttondown") ? 1 : 0) | (mods.includes("rightbuttondown") ? 2 : 0)
        | (mods.includes("middlebuttondown") ? 4 : 0);
      void this.send("Input.dispatchMouseEvent", {
        type: event.type === "mouseDown" ? "mousePressed" : event.type === "mouseUp" ? "mouseReleased" : "mouseMoved",
        x: event.x - left, y: event.y - top, button: event.button ?? "none",
        clickCount: event.clickCount, buttons, modifiers,
      }, frame).catch(err => {
        if (frameSessions.get(frameId) === frame) console.error("Frame input failed", err);
      });
    };
  }

  async attachForBuffer(
    bufferId: number,
    runtimeGen: number,
    contents: Electron.WebContents,
    isCurrent: () => boolean
  ): Promise<void> {
    const contentsId = contents.id;
    await this.connect();
    if (!isCurrent()) throw new Error("Runtime cancelled");
    const targets = await this.listPageTargets();
    if (!isCurrent()) throw new Error("Runtime cancelled");
    const target = targets.find((page) => webContents.fromDevToolsTargetId(page.id)?.id === contentsId);
    if (!target) throw new Error("No DevTools target for web contents " + contentsId);

    const res = (await this.send("Target.attachToTarget", {
      targetId: target.id,
      flatten: true,
    })) as { sessionId: string };

    const sessionId = res.sessionId;
    // The renderer may have gone away while Chrome was attaching. Never
    // replace the session of its successor with a late reply.
    if (!isCurrent()) {
      await this.send("Target.detachFromTarget", { sessionId }).catch(() => {});
      throw new Error("Runtime cancelled");
    }
    const session: AttachedTargetSession = { targetId: target.id, sessionId, bufferId, runtimeGen, frameSessions: new Map() };
    this.targetsBySession.set(sessionId, session);
    this.sessionByBuffer.set(bufferId, sessionId);

    await this.send("Target.setAutoAttach", {
      autoAttach: true, waitForDebuggerOnStart: false, flatten: true,
      filter: [{ type: "iframe" }, { exclude: true }],
    }, sessionId);
    await this.send("Page.enable", {}, sessionId);
    await this.send("Page.addScriptToEvaluateOnNewDocument", SELECT_PICKER, sessionId);
    await this.send("DOM.enable", {}, sessionId);
    await this.send("Emulation.setFocusEmulationEnabled", { enabled: true }, sessionId);
    await this.send("Page.setInterceptFileChooserDialog", { enabled: true }, sessionId);
    if (!isCurrent()) throw new Error("Runtime cancelled");

    // Electron's internal handler opens a native sheet alongside CDP, or answers
    // false immediately with disableDialogs. Let the terminal answer via CDP
    // instead, and cancel locally if this session is no longer connected.
    const socket = this.ws;
    const events: NodeJS.EventEmitter = contents;
    events.removeAllListeners("-run-dialog");
    events.on("-run-dialog", (_info, reply: (accept: boolean, text: string) => void) => {
      session.cancelDialog = () => {
        session.cancelDialog = undefined;
        reply(false, "");
      };
      if (socket?.readyState !== WebSocket.OPEN || this.sessionByBuffer.get(bufferId) !== sessionId) {
        session.cancelDialog();
      }
    });
  }

  forgetDocument(bufferId: number): void {
    const session = this.sessionByBuffer.get(bufferId);
    if (session) this.targetsBySession.get(session)?.cancelDialog?.();
    for (const [id, sid] of this.openDialogSessions) {
      if (sid === session) this.openDialogSessions.delete(id);
    }
    for (const [id, chooser] of this.openFileChoosers) {
      if (chooser.sessionId === session) this.openFileChoosers.delete(id);
    }
  }

  async detachBuffer(bufferId: number): Promise<void> {
    const sessionId = this.sessionByBuffer.get(bufferId);
    if (!sessionId) return;
    this.forgetDocument(bufferId);
    this.sessionByBuffer.delete(bufferId);
    this.targetsBySession.delete(sessionId);

    if (this.ws && this.ws.readyState === WebSocket.OPEN) {
      await this.send("Target.detachFromTarget", { sessionId }).catch(() => {});
    }
  }

  async respondDialog(reqId: number, accept: boolean, promptText: string | null): Promise<void> {
    const sessionId = this.openDialogSessions.get(reqId);
    if (!sessionId) return;
    this.openDialogSessions.delete(reqId);
    await this.send(
      "Page.handleJavaScriptDialog",
      {
        accept,
        ...(promptText !== null ? { promptText } : {}),
      },
      sessionId
    );
  }

  async respondFileChooser(reqId: number, files: string[]): Promise<void> {
    const entry = this.openFileChoosers.get(reqId);
    if (!entry) return;
    this.openFileChoosers.delete(reqId);
    if (entry.backendNodeId !== undefined) {
      await this.send(
        "DOM.setFileInputFiles",
        {
          backendNodeId: entry.backendNodeId,
          files,
        },
        entry.sessionId
      );
    }
  }

  private send(
    method: string,
    params: Record<string, unknown>,
    sessionId?: string
  ): Promise<unknown> {
    if (!this.ws || this.ws.readyState !== WebSocket.OPEN) {
      return Promise.reject(new Error("CDP WebSocket not connected"));
    }
    const id = this.rpcId++;
    const msg: Record<string, unknown> = { id, method, params };
    if (sessionId) msg.sessionId = sessionId;

    return new Promise((resolve, reject) => {
      this.pending.set(id, { resolve, reject });
      this.ws!.send(JSON.stringify(msg));
    });
  }

  private handleMessage(raw: string): void {
    let data: Record<string, unknown>;
    try {
      data = JSON.parse(raw) as Record<string, unknown>;
    } catch {
      return;
    }

    if (typeof data.id === "number") {
      const p = this.pending.get(data.id);
      if (!p) return;
      this.pending.delete(data.id);
      if (data.error) {
        p.reject(new Error(JSON.stringify(data.error)));
      } else {
        p.resolve(data.result);
      }
      return;
    }

    const method = data.method;
    const sessionId = data.sessionId;
    if (typeof method !== "string" || typeof sessionId !== "string") return;
    const target = this.targetsBySession.get(sessionId);
    if (!target) return;
    const params = (data.params ?? {}) as Record<string, unknown>;

    if (method === "Target.attachedToTarget") {
      const info = params.targetInfo as { type: string; targetId: string };
      if (info.type === "iframe") {
        const child = String(params.sessionId);
        target.frameSessions.set(info.targetId, child);
        void this.send("Page.addScriptToEvaluateOnNewDocument", SELECT_PICKER, child).catch(err => {
          if (target.frameSessions.get(info.targetId) === child) console.error("Frame picker failed", err);
        });
      }
    } else if (method === "Target.detachedFromTarget") {
      for (const [id, child] of target.frameSessions) {
        if (child === params.sessionId) target.frameSessions.delete(id);
      }
    } else if (method === "Page.javascriptDialogOpening") {
      const reqId = this.nextReqId++;
      this.openDialogSessions.set(reqId, sessionId);
      const rawKind = String(params.type ?? "alert");
      const kind =
        rawKind === "confirm" || rawKind === "prompt"
          ? rawKind
          : rawKind === "beforeunload"
            ? "before_unload"
            : "alert";
      this.onDialog({
        reqId,
        bufferId: target.bufferId,
        runtimeGen: target.runtimeGen,
        kind,
        message: String(params.message ?? ""),
        defaultText:
          typeof params.defaultPrompt === "string" ? params.defaultPrompt : null,
      });
    } else if (method === "Page.javascriptDialogClosed") {
      target.cancelDialog = undefined;
    } else if (method === "Page.fileChooserOpened") {
      const reqId = this.nextReqId++;
      const backendNodeId =
        typeof params.backendNodeId === "number" ? params.backendNodeId : undefined;
      this.openFileChoosers.set(reqId, { sessionId, backendNodeId });
      this.onFileChooser({
        reqId,
        bufferId: target.bufferId,
        runtimeGen: target.runtimeGen,
        multiple: params.mode === "selectMultiple",
      });
    }
  }
}
