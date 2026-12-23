import { observeInspectorFocus } from "./inspector-focus";
import type { DevToolsRequest } from "./protocol";
import * as path from "node:path";
import { BrowserWindow, ipcMain, nativeTheme, screen, session, shell } from "electron";
import type { Event, OffscreenSharedTexture, NativeImage } from "electron";

import { PageMouse } from "./mouse";
import { BlockerManager } from "./blocker";
import { CdpBridge } from "./cdp";
import {
  emitEvent,
  type DocumentPolicy,
  type DownloadAction,
  type EngineInputEvent,
  type EngineRequest,
  type KeyCode,
  type Modifiers,
} from "./protocol";
import { applyPartitionProxy } from "./proxy";
import { cleanupShmPool, copyNativeImageToShm, copySharedTextureToShm, type ShmFrameOutput } from "./shm";

type RuntimeRequest = Extract<EngineRequest, { type: "create_runtime" }>;
const DOCUMENT_POLICY_TIMEOUT_MS = 5000;
const MAX_FRAMES_IN_FLIGHT = 2;
const LOAD_PROGRESS = { started: 8, committed: 45, domReady: 75, finished: 100, stopped: 0 };
const SUBFRAME_SELECTION_JS = `(() => {
  let el = document.activeElement;
  while (el && el.shadowRoot && el.shadowRoot.activeElement) {
    el = el.shadowRoot.activeElement;
  }
  if (el && typeof el.tagName === "string") {
    const tag = el.tagName.toLowerCase();
    const isPassword = tag === "input" && ((el.type || "text").toLowerCase() === "password");
    if ((tag === "textarea" || (tag === "input" && !isPassword))
        && typeof el.selectionStart === "number"
        && typeof el.selectionEnd === "number"
        && el.selectionStart !== el.selectionEnd) {
      return String(el.value || "").slice(el.selectionStart, el.selectionEnd);
    }
  }
  const sel = window.getSelection();
  return sel ? sel.toString() : "";
})()`;

interface RuntimeSlot {
  inspected?: RuntimeSlot;
  inspector?: RuntimeSlot;
  bufferId: number;
  runtimeGen: number;
  partition: string;
  win: BrowserWindow;
  permissionProfile: string | null;
  allowedPermissions: Set<string>;
  mediaGranted: boolean;
  pendingMedia: number;
  gpuOsr: boolean;
  painting: boolean;
  allowPartial: boolean;
  focused: boolean;
  dpr: number;
  wholeSurfaceNext: boolean;
  framesInFlight: Set<number>;
  paintDeferred: boolean;
  capturing: boolean;
  capturePending: boolean;
  lastFullSize: { width: number; height: number } | null;
  patchesSinceFull: number;
  mouse: PageMouse;
  cssCounter: number;
  cssKeys: Map<string, string>;
  hintRects: Map<number, { x: number; y: number; width: number; height: number }>;
}

function isCapturePermission(permission: string): boolean {
  return permission === "media" || permission === "display-capture";
}

function cssSize(widthPx: number, heightPx: number, dpr: number): { width: number; height: number } {
  const scale = dpr > 0 && Number.isFinite(dpr) ? dpr : 1;
  return {
    width: Math.max(1, Math.floor(widthPx / scale)),
    height: Math.max(1, Math.floor(heightPx / scale)),
  };
}

function currentDisplayScale(): number {
  try {
    return (
      screen.getDisplayNearestPoint(screen.getCursorScreenPoint()).scaleFactor ||
      screen.getPrimaryDisplay().scaleFactor ||
      1
    );
  } catch {
    return 1;
  }
}

export class RuntimeManager {
  private downloadSessions = new WeakSet<Electron.Session>();
  private defaultUserAgents = new WeakMap<Electron.Session, string>();
  private transfers = new Map<string, { item: Electron.DownloadItem; bufferId: number }>();
  private retries = new Map<number, { id: string; source: number | null; started: () => void }>();
  private pendingPopups = new Map<number, { win: BrowserWindow; parent: RuntimeSlot; req: RuntimeRequest }>();
  private runtimes = new Map<number, RuntimeSlot>();
  private byWebContentsId = new Map<number, RuntimeSlot>();
  private blocker = new BlockerManager(url => this.requestDocumentPolicy(url));
  private nextDocumentRequest = 1;
  private pendingPolicies = new Map<number, (policy: DocumentPolicy) => void>();
  private cdp: CdpBridge;
  private pendingPreloadRpcs = new Map<
    number,
    { slot: RuntimeSlot; resolve: (payload: unknown) => void; reject: (err: Error) => void }
  >();
  private pendingPermissions = new Map<number, (allow: boolean, remember: boolean) => void>();
  private pendingPrompts = new Map<
    number,
    { bufferId: number; runtimeGen: number; resolve: (val: string | null) => void }
  >();
  private nextPreloadReqId = 1;
  private nextPermReqId = 1;
  private nextPromptReqId = 500_000;

  constructor(private readonly debugPort: number) {
    this.cdp = new CdpBridge(
      debugPort,
      (dlg) => {
        emitEvent({
          type: "dialog_requested",
          req_id: dlg.reqId,
          buffer_id: dlg.bufferId,
          runtime_gen: dlg.runtimeGen,
          kind: dlg.kind,
          message: dlg.message,
          default_text: dlg.defaultText,
        });
      },
      (fc) => {
        emitEvent({
          type: "file_chooser_requested",
          req_id: fc.reqId,
          buffer_id: fc.bufferId,
          runtime_gen: fc.runtimeGen,
          multiple: fc.multiple,
          accept: [],
        });
      }
    );

    this.registerPreloadIpcHandlers();
  }

  private registerPreloadIpcHandlers(): void {
    ipcMain.on("sunami:document-scripts", ev => {
      const frame = ev.senderFrame;
      ev.returnValue = frame && frame === ev.sender.mainFrame
        ? this.blocker.takeDocumentScripts(ev.sender.id, frame.url)
        : null;
    });

    ipcMain.on(
      "sunami:reply",
      (ev, msg: { reqId: number; ok: boolean; payload: unknown }) => {
        const slot = this.byWebContentsId.get(ev.sender.id);
        if (!slot) return;
        const pending = this.pendingPreloadRpcs.get(msg.reqId);
        if (pending?.slot !== slot) return;
        this.pendingPreloadRpcs.delete(msg.reqId);
        if (msg.ok) {
          pending.resolve(msg.payload);
        } else {
          pending.reject(new Error("preload RPC rejected"));
        }
      }
    );

    ipcMain.on(
      "sunami:editable-focus",
      (ev, msg: { isEditable: boolean; tag: string }) => {
        const slot = this.byWebContentsId.get(ev.sender.id);
        if (!slot) return;
        emitEvent({
          type: "editable_focus_changed",
          buffer_id: slot.bufferId,
          runtime_gen: slot.runtimeGen,
          is_editable: Boolean(msg.isEditable),
          tag: String(msg.tag ?? ""),
        });
      }
    );

    ipcMain.on("sunami:open-new-tab", (ev, msg: { url: string }) => {
      const slot = this.byWebContentsId.get(ev.sender.id);
      if (!slot || typeof msg.url !== "string") return;
      emitEvent({
        type: "open_popup_requested",
        parent_buffer_id: slot.bufferId,
        runtime_gen: slot.runtimeGen,
        url: msg.url,
        disposition: "background-tab",
        partition: slot.partition,
      });
    });

    ipcMain.on(
      "sunami:js-prompt",
      (ev, msg: { message?: unknown; defaultText?: unknown } | undefined) => {
        const slot = this.byWebContentsId.get(ev.sender.id);
        if (!slot || slot.win.isDestroyed() || !ev.senderFrame) {
          ev.returnValue = null;
          return;
        }
        const wc = slot.win.webContents;
        const reqId = this.nextPromptReqId++;
        const rawMsg = typeof msg?.message === "string" ? msg.message : "";
        const rawDefault = typeof msg?.defaultText === "string" ? msg.defaultText : "";
        const message = rawMsg.slice(0, 4096);
        const defaultText = rawDefault.slice(0, 4096);

        let done = false;
        const onAbort = () => finish(null);
        const finish = (val: string | null) => {
          if (done) return;
          done = true;
          this.pendingPrompts.delete(reqId);
          wc.off("destroyed", onAbort);
          wc.off("render-process-gone", onAbort);
          try {
            ev.returnValue = val;
          } catch {
            // Ignored if IPC sender frame already tore down.
          }
        };
        wc.once("destroyed", onAbort);
        wc.once("render-process-gone", onAbort);
        this.pendingPrompts.set(reqId, {
          bufferId: slot.bufferId,
          runtimeGen: slot.runtimeGen,
          resolve: finish,
        });
        emitEvent({
          type: "dialog_requested",
          req_id: reqId,
          buffer_id: slot.bufferId,
          runtime_gen: slot.runtimeGen,
          kind: "prompt",
          message,
          default_text: defaultText,
        });
      }
    );
  }

  private requestDocumentPolicy(url: string): Promise<DocumentPolicy> {
    const reqId = this.nextDocumentRequest++;
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        this.pendingPolicies.delete(reqId);
        reject(new Error("Document policy timed out"));
      }, DOCUMENT_POLICY_TIMEOUT_MS);
      this.pendingPolicies.set(reqId, policy => {
        this.pendingPolicies.delete(reqId);
        clearTimeout(timer);
        resolve(policy);
      });
      emitEvent({ type: "document_policy_requested", req_id: reqId, url });
    });
  }

  async handleRequest(req: EngineRequest): Promise<void> {
    switch (req.type) {
      case "respond_document_policy":
        this.pendingPolicies.get(req.req_id)?.(req.policy);
        break;
      case "set_devtools_theme": {
        const slot = this.getSlot(req.buffer_id, req.runtime_gen);
        if (slot?.inspected) await this.applyInspectorTheme(slot, req.dark);
        this.replyOk(req.req_id, {});
        break;
      }
      case "create_devtools":
      case "create_runtime": {
        try {
          if (req.type === "create_devtools") await this.createDevTools(req);
          else await this.createRuntime(req);
          this.replyOk(req.req_id, {});
        } catch (err) {
          this.replyErr(req.req_id, err);
        }
        break;
      }
      case "control_download":
        try {
          await this.controlDownload(req.action);
          this.replyOk(req.req_id, {});
        } catch (err) {
          this.replyErr(req.req_id, err);
        }
        break;
      case "adopt_popup": {
        const popup = this.pendingPopups.get(req.popup_id);
        this.pendingPopups.delete(req.popup_id);
        try {
          if (!popup || popup.win.isDestroyed()) throw new Error("Popup already closed");
          if (req.buffer_id === null || !this.getSlot(popup.parent.bufferId, popup.parent.runtimeGen)) {
            popup.win.destroy();
          } else {
            await this.createRuntime({ ...popup.req, buffer_id: req.buffer_id, runtime_gen: req.runtime_gen }, popup.win);
          }
          this.replyOk(req.req_id, {});
        } catch (err) {
          if (popup && !popup.win.isDestroyed()) popup.win.destroy();
          this.replyErr(req.req_id, err);
        }
        break;
      }
      case "destroy_runtime":
        try {
          await this.destroyRuntime(req.buffer_id, req.runtime_gen);
          this.replyOk(req.req_id, {});
        } catch (err) {
          this.replyErr(req.req_id, err);
        }
        break;
      case "release_partition":
        try {
          if (!req.partition || req.partition.startsWith("persist:") ||
              [...this.runtimes.values()].some(slot => slot.partition === req.partition)) {
            throw new Error("Partition must be ephemeral and unused");
          }
          const sess = session.fromPartition(req.partition);
          await sess.clearStorageData();
          await sess.clearCache();
          this.replyOk(req.req_id, {});
        } catch (err) {
          this.replyErr(req.req_id, err);
        }
        break;
      case "navigate": {
        const slot = this.getSlot(req.buffer_id, req.runtime_gen);
        if (slot && !slot.inspected) void slot.win.loadURL(req.url).catch(() => {});
        break;
      }
      case "history_step": {
        const slot = this.getSlot(req.buffer_id, req.runtime_gen);
        if (slot) {
          if (req.delta < 0 && slot.win.webContents.navigationHistory.canGoBack()) {
            slot.win.webContents.navigationHistory.goBack();
          } else if (req.delta > 0 && slot.win.webContents.navigationHistory.canGoForward()) {
            slot.win.webContents.navigationHistory.goForward();
          }
        }
        break;
      }
      case "reload": {
        const slot = this.getSlot(req.buffer_id, req.runtime_gen);
        if (slot) {
          if (req.ignore_cache) slot.win.webContents.reloadIgnoringCache();
          else slot.win.webContents.reload();
        }
        break;
      }
      case "frame_consumed": {
        const slot = this.getSlot(req.buffer_id, req.runtime_gen);
        if (slot?.framesInFlight.delete(req.seq) && slot.painting && slot.paintDeferred) {
          await this.refreshFrame(slot);
        }
        break;
      }
      case "request_full_frame": {
        const slot = this.getSlot(req.buffer_id, req.runtime_gen);
        if (slot?.painting) await this.refreshFrame(slot);
        break;
      }
      case "resize_viewport": {
        const slot = this.getSlot(req.buffer_id, req.runtime_gen);
        if (slot) {
          if (req.viewport.dpr > 0 && Number.isFinite(req.viewport.dpr)) {
            slot.dpr = req.viewport.dpr;
          }
          const size = cssSize(req.viewport.width_px, req.viewport.height_px, slot.dpr);
          slot.win.setContentSize(size.width, size.height, false);
          slot.wholeSurfaceNext = true;
          slot.patchesSinceFull = 0;
          slot.lastFullSize = null;
          slot.win.webContents.invalidate();
        }
        break;
      }
      case "set_painting": {
        const slot = this.getSlot(req.buffer_id, req.runtime_gen);
        if (slot) {
          const wasPainting = slot.painting;
          const wasPartial = slot.allowPartial;
          slot.painting = req.enabled;
          slot.allowPartial = Boolean(req.allow_partial);
          if (req.enabled) {
            if (!wasPainting || (wasPartial && !slot.allowPartial)) {
              slot.wholeSurfaceNext = true;
              slot.patchesSinceFull = 0;
              if (!wasPainting) {
                this.focusSlot(slot);
                slot.win.webContents.startPainting();
              }
              slot.win.webContents.invalidate();
            }
          } else {
            slot.focused = false;
            slot.win.webContents.stopPainting();
          }
        }
        break;
      }
      case "send_input": {
        const slot = this.getSlot(req.buffer_id, req.runtime_gen);
        if (slot) this.dispatchInput(slot, req.input);
        break;
      }
      case "insert_text": {
        const slot = this.getSlot(req.buffer_id, req.runtime_gen);
        if (slot) void slot.win.webContents.insertText(req.text);
        break;
      }
      case "query_hints": {
        try {
          const slot = this.getSlot(req.buffer_id, req.runtime_gen);
          if (!slot) {
            this.replyOk(req.req_id, { hints: [] });
            return;
          }
          const payload = (await this.invokePreload(slot, "sunami:query-hints", {
            chars: req.chars,
          })) as {
            hints?: Array<{
              hint_id: number;
              rect: { x: number; y: number; width: number; height: number };
            }>;
          };
          slot.hintRects.clear();
          for (const h of payload?.hints ?? []) {
            slot.hintRects.set(h.hint_id, h.rect);
          }
          this.replyOk(req.req_id, payload);
        } catch (err) {
          this.replyErr(req.req_id, err);
        }
        break;
      }
      case "filter_hints": {
        const slot = this.getSlot(req.buffer_id, req.runtime_gen);
        if (slot) {
          slot.win.webContents.send("sunami:filter-hints", {
            matchingIds: req.matching_hint_ids,
          });
        }
        break;
      }
      case "clear_hints": {
        const slot = this.getSlot(req.buffer_id, req.runtime_gen);
        if (slot) {
          slot.hintRects.clear();
          slot.win.webContents.send("sunami:clear-hints");
        }
        break;
      }
      case "click_hint": {
        const slot = this.getSlot(req.buffer_id, req.runtime_gen);
        if (slot) {
          const rect = slot.hintRects.get(req.hint_id);
          if (!req.new_tab && rect && rect.width > 0 && rect.height > 0) {
            this.focusSlot(slot);
            const x = Math.round(rect.x + rect.width / 2);
            const y = Math.round(rect.y + rect.height / 2);
            slot.win.webContents.sendInputEvent({
              type: "mouseDown",
              x,
              y,
              button: "left",
              clickCount: 1,
            });
            slot.win.webContents.sendInputEvent({
              type: "mouseUp",
              x,
              y,
              button: "left",
              clickCount: 1,
            });
            slot.win.webContents.send("sunami:focus-hint-if-editable", {
              hintId: req.hint_id,
            });
          } else {
            slot.win.webContents.send("sunami:click-hint", {
              hintId: req.hint_id,
              newTab: req.new_tab,
            });
          }
        }
        break;
      }
      case "query_headings": {
        try {
          const slot = this.getSlot(req.buffer_id, req.runtime_gen);
          if (!slot) {
            this.replyOk(req.req_id, { headings: [] });
            return;
          }
          const payload = await this.invokePreload(slot, "sunami:query-headings", {});
          this.replyOk(req.req_id, payload);
        } catch (err) {
          this.replyErr(req.req_id, err);
        }
        break;
      }
      case "query_selection": {
        try {
          const slot = this.getSlot(req.buffer_id, req.runtime_gen);
          if (!slot) {
            this.replyOk(req.req_id, { text: "" });
            return;
          }
          const payload = (await this.invokePreload(slot, "sunami:query-selection", {})) as {
            text?: string;
          };
          let text = typeof payload?.text === "string" ? payload.text : "";
          if (!text) {
            const mainFrame = slot.win.webContents.mainFrame;
            const subframes = mainFrame.framesInSubtree.filter(
              (frame) => frame !== mainFrame && !frame.isDestroyed()
            );
            for (const frame of subframes) {
              let timer: ReturnType<typeof setTimeout> | undefined;
              try {
                const subText = await Promise.race([
                  frame.executeJavaScript(SUBFRAME_SELECTION_JS, false) as Promise<unknown>,
                  new Promise<null>((resolve) => {
                    timer = setTimeout(() => resolve(null), 500);
                  }),
                ]);
                if (typeof subText === "string" && subText.length > 0) {
                  text = subText;
                  break;
                }
              } catch {
                // Ignore destroyed or unresponsive subframes.
              } finally {
                if (timer) clearTimeout(timer);
              }
            }
          }
          this.replyOk(req.req_id, { text });
        } catch (err) {
          this.replyErr(req.req_id, err);
        }
        break;
      }
      case "scroll_to_y": {
        const slot = this.getSlot(req.buffer_id, req.runtime_gen);
        slot?.win.webContents.send("sunami:scroll-to-y", req.y_px);
        break;
      }
      case "scroll_by": {
        const slot = this.getSlot(req.buffer_id, req.runtime_gen);
        slot?.win.webContents.send("sunami:scroll-by", req.dx, req.dy);
        break;
      }
      case "extract_reader": {
        try {
          const slot = this.getSlot(req.buffer_id, req.runtime_gen);
          if (!slot) throw new Error("runtime not live");
          const payload = await this.invokePreload(slot, "sunami:extract-reader", {});
          this.replyOk(req.req_id, payload);
        } catch (err) {
          this.replyErr(req.req_id, err);
        }
        break;
      }
      case "set_zoom": {
        const slot = this.getSlot(req.buffer_id, req.runtime_gen);
        if (slot) slot.win.webContents.setZoomFactor(req.factor);
        break;
      }
      case "find_in_page": {
        const slot = this.getSlot(req.buffer_id, req.runtime_gen);
        if (slot) {
          if (req.stop) {
            slot.win.webContents.stopFindInPage("clearSelection");
          } else if (req.text) {
            slot.win.webContents.findInPage(req.text, {
              forward: req.forward,
              matchCase: req.match_case,
              findNext: req.find_next,
            });
          }
        }
        break;
      }
      case "execute_script": {
        try {
          const slot = this.getSlot(req.buffer_id, req.runtime_gen);
          if (!slot) throw new Error("runtime not live");
          const res = await slot.win.webContents.executeJavaScript(req.js, true);
          this.replyOk(req.req_id, res ?? null);
        } catch (err) {
          this.replyErr(req.req_id, err);
        }
        break;
      }
      case "insert_css": {
        try {
          const slot = this.getSlot(req.buffer_id, req.runtime_gen);
          if (!slot) throw new Error("runtime not live");
          const electronKey = await slot.win.webContents.insertCSS(req.css);
          slot.cssCounter += 1;
          const id = `css_${slot.cssCounter}`;
          slot.cssKeys.set(id, electronKey);
          this.replyOk(req.req_id, { css_key: id });
        } catch (err) {
          this.replyErr(req.req_id, err);
        }
        break;
      }
      case "remove_css": {
        try {
          const slot = this.getSlot(req.buffer_id, req.runtime_gen);
          if (slot) {
            const ek = slot.cssKeys.get(req.css_key);
            if (ek) {
              slot.cssKeys.delete(req.css_key);
              await slot.win.webContents.removeInsertedCSS(ek);
            }
          }
          this.replyOk(req.req_id, {});
        } catch (err) {
          this.replyErr(req.req_id, err);
        }
        break;
      }
      case "set_partition_proxy": {
        try {
          const sess = session.fromPartition(req.partition);
          await applyPartitionProxy(sess, req.config);
          this.replyOk(req.req_id, {});
        } catch (err) {
          this.replyErr(req.req_id, err);
        }
        break;
      }
      case "set_no_script": {
        const slot = this.getSlot(req.buffer_id, req.runtime_gen);
        if (slot) this.blocker.setNoScript(slot.win.webContents.id, req.enabled);
        break;
      }
      case "update_blocker_rules":
        this.blocker.setRules(req.rules);
        break;
      case "set_blocker_enabled": {
        const slot = this.getSlot(req.buffer_id, req.runtime_gen);
        if (slot) this.blocker.setBlockerEnabled(slot.win.webContents.id, req.enabled);
        break;
      }
      case "respond_permission": {
        const cb = this.pendingPermissions.get(req.req_id);
        if (cb) {
          this.pendingPermissions.delete(req.req_id);
          cb(req.allow, req.remember);
        }
        break;
      }
      case "respond_dialog": {
        const pendingPrompt = this.pendingPrompts.get(req.req_id);
        if (pendingPrompt) {
          pendingPrompt.resolve(req.accept ? (req.prompt_text ?? "") : null);
        } else {
          await this.cdp.respondDialog(req.req_id, req.accept, req.prompt_text);
        }
        break;
      }
      case "respond_file_chooser":
        await this.cdp.respondFileChooser(req.req_id, req.files);
        break;
      case "list_devtools_targets": {
        try {
          const targets = await this.cdp.attachedPageTargets();
          this.replyOk(req.req_id, {
            targets: targets.map((t) => ({
              buffer_id: t.buffer_id,
              runtime_gen: t.runtime_gen,
              id: t.id,
              title: t.title,
              url: t.url,
              web_socket_debugger_url: t.webSocketDebuggerUrl ?? null,
              devtools_frontend_url: t.webSocketDebuggerUrl
                ? `devtools://devtools/bundled/inspector.html?ws=${t.webSocketDebuggerUrl.replace(/^wss?:\/\//, "")}`
                : t.devtoolsFrontendUrl
                  ? t.devtoolsFrontendUrl.startsWith("/")
                    ? `http://127.0.0.1:${this.debugPort}${t.devtoolsFrontendUrl}`
                    : t.devtoolsFrontendUrl
                  : null,
            })),
          });
        } catch (err) {
          this.replyErr(req.req_id, err);
        }
        break;
      }
      case "query_sleep_readiness": {
        try {
          const slot = this.getSlot(req.buffer_id, req.runtime_gen);
          if (!slot) throw new Error("Runtime unavailable for sleep readiness");
          const p = await this.invokePreload(slot, "sunami:query-dirty-form", {}) as { dirtyForm?: boolean };
          if (typeof p?.dirtyForm !== "boolean") throw new Error("Form readiness unavailable");
          const contents = slot.win.webContents;
          const audible = contents.isCurrentlyAudible();
          const transferActive = this.blocker.hasUpload(contents.id) ||
            [...this.transfers.values()].some(transfer => transfer.bufferId === slot.bufferId);
          this.replyOk(req.req_id, {
            safe_to_sleep: !audible && !p.dirtyForm && !transferActive && !slot.mediaGranted && slot.pendingMedia === 0,
            audible,
            media_capture: slot.mediaGranted,
            dirty_form: p.dirtyForm,
          });
        } catch (err) {
          this.replyErr(req.req_id, err);
        }
        break;
      }
      case "shutdown":
        for (const bid of Array.from(this.runtimes.keys())) {
          const slot = this.runtimes.get(bid);
          if (slot) await this.destroyRuntime(bid, slot.runtimeGen);
        }
        cleanupShmPool();
        process.exit(0);
    }
  }

  private configureDownloads(sess: Electron.Session): void {
    if (this.downloadSessions.has(sess)) return;
    this.downloadSessions.add(sess);
    sess.on("will-download", (_ev, item, wc) => {
      const retry = this.retries.get(wc?.id);
      const slot = this.byWebContentsId.get(wc?.id);
      if (!retry && !slot) return;
      const bufferId = retry?.source ?? slot?.bufferId ?? 0;
      const downloadId = `dl_${Date.now()}_${Math.random().toString(16).slice(2, 8)}`;
      this.transfers.set(downloadId, { item, bufferId });
      retry?.started();
      const filename = item.getFilename();
      const downloadsDir = path.join(process.env.HOME || "/tmp", "Downloads");
      const savePath = path.join(downloadsDir, filename);
      item.setSavePath(savePath);
      emitEvent({
        type: "download_started",
        retry_of: retry?.id,
        download_id: downloadId,
        buffer_id: bufferId,
        url: item.getURL(),
        filename,
        total_bytes: item.getTotalBytes() || null,
        save_path: savePath,
      });
      item.on("updated", (_uev, state) => {
        emitEvent({
          type: "download_progress",
          download_id: downloadId,
          received_bytes: item.getReceivedBytes(),
          total_bytes: item.getTotalBytes() || null,
          state: state === "interrupted" ? "interrupted" : "in_progress",
        });
      });
      item.once("done", (_dev, state) => {
        this.transfers.delete(downloadId);
        emitEvent({
          type: "download_progress",
          download_id: downloadId,
          received_bytes: item.getReceivedBytes(),
          total_bytes: item.getTotalBytes() || null,
          state:
            state === "completed"
              ? "completed"
              : state === "cancelled"
                ? "cancelled"
                : "interrupted",
        });
      });
    });

  }

  private async controlDownload(action: DownloadAction): Promise<void> {
    if (action.kind === "reveal") {
      shell.showItemInFolder(action.path);
      return;
    }
    if (action.kind === "cancel") {
      const transfer = this.transfers.get(action.id);
      if (!transfer) throw new Error("Download is no longer active");
      transfer.item.cancel();
      return;
    }
    const sess = session.fromPartition(action.partition);
    this.configureDownloads(sess);
    const win = new BrowserWindow({ show: false, webPreferences: { session: sess, sandbox: true } });
    const id = win.webContents.id;
    let timer: NodeJS.Timeout | undefined;
    try {
      await new Promise<void>((resolve, reject) => {
        timer = setTimeout(() => reject(new Error("Download did not start")), 10000);
        this.retries.set(id, { id: action.id, source: action.source, started: resolve });
        win.webContents.downloadURL(action.url);
      });
    } finally {
      clearTimeout(timer);
      this.retries.delete(id);
      win.destroy();
    }
  }

  private applySessionUserAgent(sess: Electron.Session, userAgent: string | null): void {
    // Keep Electron's default UA untouched unless customized (avoids breaking sites like Google sign-in),
    // while recording the original UA so reverting config via reload-config restores it for new runtimes.
    const custom = userAgent?.trim() || null;
    if (custom) {
      if (!this.defaultUserAgents.has(sess)) {
        this.defaultUserAgents.set(sess, sess.getUserAgent());
      }
      sess.setUserAgent(custom);
    } else {
      const original = this.defaultUserAgents.get(sess);
      if (original !== undefined) {
        sess.setUserAgent(original);
        this.defaultUserAgents.delete(sess);
      }
    }
  }

  private createSurface(req: RuntimeRequest | DevToolsRequest, adopted?: BrowserWindow) {
    const page = req.type === "create_runtime" ? req : undefined;
    const partition = page?.partition ?? `sunami-inspector-${req.buffer_id}-${req.runtime_gen}`;
    const dpr =
      req.viewport.dpr > 0 && Number.isFinite(req.viewport.dpr)
        ? req.viewport.dpr
        : currentDisplayScale();
    const size = cssSize(req.viewport.width_px, req.viewport.height_px, dpr);

    const offscreen: Electron.Offscreen = req.gpu_osr
      ? {
          useSharedTexture: true,
          sharedTexturePixelFormat: "argb",
          deviceScaleFactor: dpr,
        }
      : {
          useSharedTexture: false,
          deviceScaleFactor: dpr,
        };

    const windowOptions: Electron.BrowserWindowConstructorOptions = {
      frame: false,
      skipTaskbar: true,
      fullscreenable: false,
      resizable: false,
      acceptFirstMouse: true,
      width: size.width,
      height: size.height,
      useContentSize: true,
      show: false,
      paintWhenInitiallyHidden: true,
      backgroundColor: "#ffffff",
      webPreferences: {
        partition,
        preload: page ? path.join(__dirname, "preload.js") : undefined,
        contextIsolation: true,
        sandbox: true,
        nodeIntegration: false,
        nodeIntegrationInWorker: false,
        // A popup can run scripts before it has a terminal buffer and CDP session.
        disableDialogs: true,
        webSecurity: true,
        allowRunningInsecureContent: false,
        backgroundThrottling: false,
        offscreen,
      },
    };
    const win = adopted ?? new BrowserWindow(windowOptions);
    const slot: RuntimeSlot = {
      bufferId: req.buffer_id,
      runtimeGen: req.runtime_gen,
      partition,
      win,
      permissionProfile: page?.permission_profile ?? null,
      allowedPermissions: new Set((page?.allowed_permissions ?? []).map(tuple => JSON.stringify(tuple))),
      mediaGranted: false,
      pendingMedia: 0,
      gpuOsr: req.gpu_osr,
      painting: true,
      allowPartial: Boolean(req.allow_partial),
      focused: false,
      dpr,
      wholeSurfaceNext: true,
      framesInFlight: new Set(),
      paintDeferred: false,
      capturing: false,
      capturePending: false,
      lastFullSize: null,
      patchesSinceFull: 0,
      mouse: new PageMouse(win.webContents, (x, y) => this.cdp.frameMouseAt(req.buffer_id, x, y)),
      cssCounter: 0,
      cssKeys: new Map(),
      hintRects: new Map(),
    };

    this.runtimes.set(req.buffer_id, slot);
    this.byWebContentsId.set(win.webContents.id, slot);
    win.webContents.setFrameRate(Math.max(1, Math.min(240, req.max_fps || 60)));
    let lastCursor = "default";
    win.webContents.on("cursor-changed", (_event, type) => {
      // Chromium calls its ordinary arrow "pointer" and its link cursor "hand".
      const cursor = type === "pointer" ? "default" : type;
      if (cursor === lastCursor) return;
      lastCursor = cursor;
      emitEvent({ type: "cursor_changed", buffer_id: slot.bufferId, runtime_gen: slot.runtimeGen, cursor });
    });
    win.webContents.on(
      "paint",
      (event: Event & { texture?: OffscreenSharedTexture }, dirtyRect, image: NativeImage) => {
        try {
          if (!slot.painting || !this.canCopyFrame(slot)) return;
          // Adopted popups can report damage without a texture or bitmap.
          // Capture the compositor output without invalidating it again.
          if (adopted && !event.texture && image.isEmpty()) {
            this.capturePopupFrame(slot);
            return;
          }
          let frame = null;
          if (slot.gpuOsr && event.texture) {
            frame = copySharedTextureToShm(
              event.texture,
              slot.allowPartial,
              slot.wholeSurfaceNext,
              slot.lastFullSize,
              slot.patchesSinceFull
            );
          } else {
            frame = copyNativeImageToShm(
              image,
              dirtyRect,
              slot.dpr,
              slot.allowPartial,
              slot.wholeSurfaceNext,
              slot.lastFullSize,
              slot.patchesSinceFull
            );
          }
          if (frame) this.emitFrame(slot, frame);
        } catch (err) {
          process.stderr.write(`[sunami-engine] paint copy error: ${String(err)}\n`);
        } finally {
          // Critical invariant: always release OffscreenSharedTexture synchronously.
          if (event.texture) {
            event.texture.release();
          }
        }
      }
    );

    return { slot, windowOptions };
  }

  private async applyInspectorTheme(slot: RuntimeSlot, dark?: boolean) {
    const theme = (dark ?? nativeTheme.shouldUseDarkColors) ? "dark" : "default";
    try {
      await slot.win.webContents.executeJavaScript(`(async () => {
        const common = await import("./core/common/common.js");
        common.Settings.Settings.instance().moduleSetting("ui-theme").set(${JSON.stringify(theme)});
      })()`);
    } catch (error) {
      process.stderr.write(`[sunami-engine] DevTools theme unavailable: ${error}\n`);
    }
  }

  private async createDevTools(req: DevToolsRequest) {
    const target = this.getSlot(req.target_id, req.target_gen);
    if (!target || target.inspected || this.runtimes.has(req.buffer_id)) {
      throw new Error("DevTools target unavailable");
    }
    const page = target.win.webContents;
    if (target.inspector || page.isDevToolsOpened()) throw new Error("Page already inspected");
    const { slot } = this.createSurface(req);
    target.inspector = slot;
    slot.inspected = target;
    const host = slot.win.webContents;
    const close = () => void this.destroyRuntime(slot.bufferId, slot.runtimeGen);
    host.setWindowOpenHandler(() => ({ action: "deny" }));
    host.once("render-process-gone", close);
    page.once("devtools-closed", close);
    try {
      await new Promise<void>((resolve, reject) => {
        const opened = () => {
          clearTimeout(timer);
          resolve();
        };
        const timer = setTimeout(() => {
          page.off("devtools-opened", opened);
          reject(new Error("DevTools attachment timed out"));
        }, 5000);
        page.once("devtools-opened", opened);
        try {
          page.setDevToolsWebContents(host);
          page.openDevTools({ mode: "detach" });
        } catch (error) {
          clearTimeout(timer);
          page.off("devtools-opened", opened);
          reject(error);
        }
      });
      if (target.inspector !== slot || page.devToolsWebContents !== host) {
        throw new Error("DevTools attachment cancelled");
      }
      await this.applyInspectorTheme(slot);
      this.focusSlot(slot);
      await observeInspectorFocus(host, is_editable => {
        if (target.inspector !== slot) return;
        emitEvent({ type: "editable_focus_changed", buffer_id: slot.bufferId,
          runtime_gen: slot.runtimeGen, is_editable, tag: "devtools" });
      });
      host.invalidate();
    } catch (error) {
      page.off("devtools-closed", close);
      await this.destroyRuntime(slot.bufferId, slot.runtimeGen);
      throw error;
    }
  }

  private async createRuntime(
    req: RuntimeRequest, adopted?: BrowserWindow
  ): Promise<void> {
    const existing = this.runtimes.get(req.buffer_id);
    if (existing) {
      await this.destroyRuntime(req.buffer_id, existing.runtimeGen);
    }

    const sess = session.fromPartition(req.partition);
    this.applySessionUserAgent(sess, req.user_agent ?? null);

    this.blocker.ensureAttached(sess);

    sess.setPermissionCheckHandler((wc, permission, requestingOrigin, details) => {
      const slot = wc && this.byWebContentsId.get(wc.id);
      if (!slot) return false;
      try {
        const origin = new URL(details.securityOrigin ?? requestingOrigin).origin;
        const embedder = new URL(wc.getURL()).origin;
        const allowed = slot.allowedPermissions.has(JSON.stringify([origin, embedder, permission]));
        if (allowed && isCapturePermission(permission)) slot.mediaGranted = true;
        return allowed;
      } catch {
        return false;
      }
    });

    sess.setPermissionRequestHandler((wc, permission, callback, details) => {
      const slot = this.byWebContentsId.get(wc.id);
      if (!slot) {
        callback(false);
        return;
      }
      const reqId = this.nextPermReqId++;
      let origin: string;
      let embedder: string;
      try {
        const source = "securityOrigin" in details ? details.securityOrigin ?? details.requestingUrl : details.requestingUrl;
        origin = new URL(source).origin;
        embedder = new URL(wc.getURL()).origin;
        if (origin === "null" || embedder === "null") throw new Error("opaque origin");
      } catch {
        callback(false);
        return;
      }
      const media = isCapturePermission(permission);
      if (media) slot.pendingMedia++;
      const cancel = () => {
        const answer = this.pendingPermissions.get(reqId);
        this.pendingPermissions.delete(reqId);
        answer?.(false, false);
      };
      wc.once("did-navigate", cancel);
      wc.once("destroyed", cancel);
      wc.once("render-process-gone", cancel);
      this.pendingPermissions.set(reqId, (allow, remember) => {
        wc.off("did-navigate", cancel);
        wc.off("destroyed", cancel);
        wc.off("render-process-gone", cancel);
        if (media) {
          slot.pendingMedia--;
          if (allow) slot.mediaGranted = true;
        }
        if (remember && slot.permissionProfile !== null) {
          const key = JSON.stringify([origin, embedder, permission]);
          for (const page of this.runtimes.values()) {
            if (page.permissionProfile !== slot.permissionProfile) continue;
            if (allow) page.allowedPermissions.add(key);
            else page.allowedPermissions.delete(key);
          }
        }
        callback(allow);
      });
      emitEvent({
        type: "permission_requested",
        req_id: reqId,
        buffer_id: slot.bufferId,
        runtime_gen: slot.runtimeGen,
        origin,
        embedder,
        permission,
      });
    });

    this.configureDownloads(sess);
    const { slot, windowOptions } = this.createSurface(req, adopted);
    const { win, dpr } = slot;

    if (!adopted) {
      try {
        await win.loadURL("about:blank");
        if (this.getSlot(slot.bufferId, slot.runtimeGen) !== slot) throw new Error("Runtime cancelled");
      } catch (err) {
        await this.destroyRuntime(slot.bufferId, slot.runtimeGen);
        throw err;
      }
    }
    if (!adopted) this.blocker.register(win.webContents.id, req.blocker_enabled, req.no_script_enabled);

    win.webContents.on("context-menu", (_event, params) => {
      emitEvent({
        type: "context_menu_requested",
        buffer_id: slot.bufferId,
        runtime_gen: slot.runtimeGen,
        link_url: params.linkURL,
        selection: params.editFlags.canCopy ? params.selectionText : "",
        editable: params.isEditable,
      });
    });
    win.webContents.setWindowOpenHandler((details) => {
      // Chromium requests a background tab for middle-clicks. Sunami loads these on first focus.
      if (details.disposition === "background-tab" && !details.postBody && /^https?:/i.test(details.url)) {
        emitEvent({
          type: "open_popup_requested", parent_buffer_id: slot.bufferId,
          runtime_gen: slot.runtimeGen, url: details.url, disposition: details.disposition, partition: slot.partition,
        });
        return { action: "deny" };
      }
      return {
        action: "allow",
        overrideBrowserWindowOptions: windowOptions,
        createWindow: (options) => {
          const child = new BrowserWindow(options);
          const contents = child.webContents;
          const popupId = contents.id;
          // Chromium can run the child's scripts before the daemon assigns a buffer.
          contents.setWindowOpenHandler(() => ({ action: "deny" }));
          this.blocker.register(popupId, req.blocker_enabled, req.no_script_enabled);
          this.pendingPopups.set(popupId, { win: child, parent: slot, req });
          child.once("closed", () => {
            this.pendingPopups.delete(popupId);
            this.blocker.clearWebContents(popupId);
          });
          emitEvent({ type: "open_popup_requested", popup_id: popupId, parent_buffer_id: slot.bufferId,
            runtime_gen: slot.runtimeGen, url: details.url, disposition: details.disposition, partition: slot.partition });
          return contents;
        },
      };
    });
    if (adopted) {
      const contentsId = win.webContents.id;
      win.once("closed", () => {
        if (this.runtimes.get(slot.bufferId) !== slot) return;
        this.cancelPreloadRequests(slot);
        this.runtimes.delete(slot.bufferId);
        this.byWebContentsId.delete(contentsId);
        void this.cdp.detachBuffer(slot.bufferId).catch(() => {});
        emitEvent({ type: "popup_closed", buffer_id: slot.bufferId, runtime_gen: slot.runtimeGen });
      });
    }

    const scheduleRenderedInvalidate = () => {
      if (win.isDestroyed() || !slot.painting) return;
      void win.webContents
        .executeJavaScriptInIsolatedWorld(1014, [
          { code: "new Promise((resolve) => requestAnimationFrame(() => resolve()))" },
        ])
        .then(() => {
          if (!win.isDestroyed() && slot.painting) {
            win.webContents.invalidate();
          }
        })
        .catch(() => {
          setTimeout(() => {
            if (!win.isDestroyed() && slot.painting) {
              win.webContents.invalidate();
            }
          }, 32);
        });
    };

    let loading = false;
    const reportLoad = (progress: number, error: string | null = null) => {
      if (this.runtimes.get(slot.bufferId) !== slot) return;
      loading = progress > LOAD_PROGRESS.stopped && progress < LOAD_PROGRESS.finished;
      emitEvent({
        type: "load_state_changed",
        buffer_id: slot.bufferId,
        runtime_gen: slot.runtimeGen,
        loading,
        progress,
        error,
      });
    };

    win.webContents.on("did-start-navigation", ({ isMainFrame, isSameDocument }) => {
      if (isMainFrame && !isSameDocument) reportLoad(LOAD_PROGRESS.started);
    });

    win.webContents.on("did-navigate", (_e, url) => {
      if (this.runtimes.get(slot.bufferId) !== slot) return;
      // A navigation started while hidden can commit a paused view after the buffer resumes.
      if (slot.painting && !win.webContents.isPainting()) win.webContents.startPainting();
      if (loading) reportLoad(LOAD_PROGRESS.committed);
      this.cancelPreloadRequests(slot);
      slot.mediaGranted = false;
      this.cdp.forgetDocument(slot.bufferId);
      emitEvent({
        type: "navigation_committed",
        buffer_id: slot.bufferId,
        runtime_gen: slot.runtimeGen,
        url,
        is_in_page: false,
      });
      scheduleRenderedInvalidate();
    });

    win.webContents.on("did-navigate-in-page", (_e, url, isMainFrame) => {
      if (!isMainFrame) return;
      emitEvent({
        type: "navigation_committed",
        buffer_id: slot.bufferId,
        runtime_gen: slot.runtimeGen,
        url,
        is_in_page: true,
      });
    });

    win.webContents.on("dom-ready", () => {
      if (loading) reportLoad(LOAD_PROGRESS.domReady);
      // A buffer switch can deliver the stationary pointer to the previous document.
      slot.mouse.refreshHover();
    });

    win.webContents.on("did-finish-load", () => {
      if (loading) reportLoad(LOAD_PROGRESS.finished);
      scheduleRenderedInvalidate();
    });

    win.webContents.on("did-stop-loading", () => {
      // ERR_ABORTED can belong to a superseded navigation. Wait for the spinner
      // to stop before clearing a load that never reached did-finish-load.
      if (loading) reportLoad(LOAD_PROGRESS.stopped);
    });

    win.webContents.on("did-fail-load", (_e, code, desc, _validatedUrl, isMainFrame) => {
      if (!isMainFrame || code === -3) return;
      reportLoad(LOAD_PROGRESS.stopped, `${desc} (${code})`);
    });

    win.webContents.on("page-title-updated", (_e, title) => {
      emitEvent({
        type: "title_updated",
        buffer_id: slot.bufferId,
        runtime_gen: slot.runtimeGen,
        title,
      });
    });

    win.webContents.on("found-in-page", (_e, result) => {
      emitEvent({
        type: "find_result",
        buffer_id: slot.bufferId,
        runtime_gen: slot.runtimeGen,
        active_match: result.activeMatchOrdinal,
        total_matches: result.matches,
        final_update: result.finalUpdate,
      });
    });

    win.webContents.on("render-process-gone", (_e, details) => {
      if (this.runtimes.get(slot.bufferId) !== slot) return;
      void this.destroyRuntime(slot.bufferId, slot.runtimeGen);
      emitEvent({
        type: "runtime_crashed",
        buffer_id: slot.bufferId,
        runtime_gen: slot.runtimeGen,
        reason: details.reason,
        exit_code: details.exitCode,
      });
    });

    const initialUrl = req.url || "about:blank";
    if (adopted) {
      reportLoad(win.webContents.isLoadingMainFrame() ? LOAD_PROGRESS.started : LOAD_PROGRESS.finished);
    }
    try {
      await this.cdp.attachForBuffer(slot.bufferId, slot.runtimeGen, win.webContents,
        () => this.getSlot(slot.bufferId, slot.runtimeGen) === slot);
      if (this.getSlot(slot.bufferId, slot.runtimeGen) !== slot) throw new Error("Runtime cancelled");
    } catch (err) {
      await this.destroyRuntime(slot.bufferId, slot.runtimeGen);
      throw err;
    }
    if (adopted) {
      const contents = win.webContents;
      emitEvent({ type: "navigation_committed", buffer_id: slot.bufferId, runtime_gen: slot.runtimeGen,
        url: contents.getURL() || initialUrl, is_in_page: false });
      emitEvent({ type: "title_updated", buffer_id: slot.bufferId, runtime_gen: slot.runtimeGen, title: contents.getTitle() });
      contents.invalidate();
    } else {
      void win.loadURL(initialUrl).catch(() => {});
    }
    this.focusSlot(slot);
  }

  private async destroyRuntime(
    bufferId: number,
    runtimeGen: number
  ): Promise<void> {
    const slot = this.runtimes.get(bufferId);
    if (!slot || slot.runtimeGen !== runtimeGen) return;

    for (const p of Array.from(this.pendingPrompts.values())) {
      if (p.bufferId === bufferId && p.runtimeGen === runtimeGen) {
        p.resolve(null);
      }
    }

    for (const popup of this.pendingPopups.values()) {
      if (popup.parent === slot && !popup.win.isDestroyed()) popup.win.destroy();
    }
    this.cancelPreloadRequests(slot);
    this.runtimes.delete(bufferId);
    this.byWebContentsId.delete(slot.win.webContents.id);
    if (slot.inspector) {
      await this.destroyRuntime(slot.inspector.bufferId, slot.inspector.runtimeGen);
    }
    if (slot.inspected) {
      slot.inspected.inspector = undefined;
      if (!slot.inspected.win.isDestroyed()) slot.inspected.win.webContents.closeDevTools();
    }
    this.blocker.clearWebContents(slot.win.webContents.id);

    await this.cdp.detachBuffer(bufferId).catch(() => {});

    if (!slot.win.isDestroyed()) {
      slot.win.destroy();
    }

    emitEvent({
      type: "runtime_destroyed",
      buffer_id: bufferId,
      runtime_gen: runtimeGen,
    });
  }

  private canCopyFrame(slot: RuntimeSlot): boolean {
    if (slot.framesInFlight.size < MAX_FRAMES_IN_FLIGHT) return true;
    // Damage after a skipped paint cannot be applied to the old base.
    slot.paintDeferred = true;
    slot.wholeSurfaceNext = true;
    return false;
  }

  private capturePopupFrame(slot: RuntimeSlot): void {
    // Coalesce damage during capture, including the last update of a scroll.
    if (slot.capturing) {
      slot.capturePending = true;
      return;
    }
    void this.refreshFrame(slot, false).catch(err => {
      if (!slot.win.isDestroyed()) process.stderr.write(`[sunami-engine] popup capture error: ${err}\n`);
    });
  }

  private async refreshFrame(slot: RuntimeSlot, invalidate = true): Promise<void> {
    slot.wholeSurfaceNext = true;
    if (!this.canCopyFrame(slot) || slot.capturing) return;
    slot.paintDeferred = false;
    slot.capturing = true;
    try {
      const contents = slot.win.webContents;
      if (invalidate) contents.invalidate();
      // A static page may have no new compositor paint after invalidation.
      const image = await contents.capturePage();
      if (slot.wholeSurfaceNext && slot.painting && this.getSlot(slot.bufferId, slot.runtimeGen) === slot
          && this.canCopyFrame(slot)) {
        const frame = copyNativeImageToShm(image, { x: 0, y: 0, ...image.getSize() },
          slot.dpr, false, true, slot.lastFullSize, 0);
        if (frame) this.emitFrame(slot, frame);
      }
    } finally {
      slot.capturing = false;
      if (slot.capturePending) {
        slot.capturePending = false;
        if (slot.painting && this.getSlot(slot.bufferId, slot.runtimeGen) === slot) this.capturePopupFrame(slot);
      }
    }
  }

  private emitFrame(slot: RuntimeSlot, frame: ShmFrameOutput): void {
    slot.framesInFlight.add(frame.seq);
    slot.paintDeferred = false;
    slot.wholeSurfaceNext = false;
    if (frame.dirtyRect) {
      slot.patchesSinceFull += 1;
    } else {
      slot.lastFullSize = { width: frame.widthPx, height: frame.heightPx };
      slot.patchesSinceFull = 0;
    }
    emitEvent({
      type: "frame_ready",
      buffer_id: slot.bufferId,
      runtime_gen: slot.runtimeGen,
      shm_name: frame.shmName,
      byte_len: frame.byteLen,
      width_px: frame.widthPx,
      height_px: frame.heightPx,
      seq: frame.seq,
      dirty_rect: frame.dirtyRect,
    });
  }

  private getSlot(bufferId: number, runtimeGen: number): RuntimeSlot | null {
    const slot = this.runtimes.get(bufferId);
    if (!slot || slot.runtimeGen !== runtimeGen || slot.win.isDestroyed()) {
      return null;
    }
    return slot;
  }

  private cancelPreloadRequests(slot: RuntimeSlot): void {
    slot.hintRects.clear();
    for (const [id, pending] of this.pendingPreloadRpcs) {
      if (pending.slot !== slot) continue;
      this.pendingPreloadRpcs.delete(id);
      pending.reject(new Error("Document closed"));
    }
  }

  private invokePreload(
    slot: RuntimeSlot,
    channel: string,
    args: Record<string, unknown>
  ): Promise<unknown> {
    const reqId = this.nextPreloadReqId++;
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        this.pendingPreloadRpcs.delete(reqId);
        reject(new Error(`preload RPC ${channel} timed out`));
      }, 3000);
      this.pendingPreloadRpcs.set(reqId, {
        slot,
        resolve: (val) => {
          clearTimeout(timer);
          resolve(val);
        },
        reject: (err) => {
          clearTimeout(timer);
          reject(err);
        },
      });
      slot.win.webContents.send(channel, { ...args, reqId });
    });
  }

  private focusSlot(slot: RuntimeSlot): void {
    if (slot.focused) return;
    for (const s of this.runtimes.values()) {
      if (s !== slot) s.focused = false;
    }
    slot.win.focus();
    slot.win.webContents.focus();
    slot.focused = true;
  }

  private dispatchInput(slot: RuntimeSlot, input: EngineInputEvent): void {
    if (input.type === "mouse_leave") {
      slot.mouse.leave();
      return;
    }
    if (input.type === "mouse") {
      if (input.mouse.kind === "down") this.focusSlot(slot);
      slot.mouse.send(input.mouse, mapModifiers(input.mouse.modifiers));
      return;
    }
    this.focusSlot(slot);
    const wc = slot.win.webContents;
    if (input.type === "key_down" || input.type === "key_up") {
      const keyCode = mapKeyCode(input.code);
      const modifiers = mapModifiers(input.modifiers);
      if (!keyCode) return;

      if (input.type === "key_down") {
        const downModifiers = input.repeat
          ? [...modifiers, "isautorepeat" as const]
          : modifiers;
        wc.sendInputEvent({
          type: "rawKeyDown",
          keyCode,
          modifiers: downModifiers,
        });
        if (
          input.code.type === "char" &&
          !input.modifiers.ctrl &&
          !input.modifiers.alt &&
          !input.modifiers.meta
        ) {
          wc.sendInputEvent({
            type: "char",
            keyCode: input.code.value,
            modifiers: downModifiers,
          });
        } else if (input.code.type === "space" && !input.modifiers.ctrl && !input.modifiers.alt && !input.modifiers.meta) {
          wc.sendInputEvent({ type: "char", keyCode: " ", modifiers: downModifiers });
        } else if (input.code.type === "enter" && !input.modifiers.ctrl && !input.modifiers.alt && !input.modifiers.meta) {
          wc.sendInputEvent({ type: "char", keyCode: "\r", modifiers: downModifiers });
        }
      } else {
        wc.sendInputEvent({
          type: "keyUp",
          keyCode,
          modifiers,
        });
      }
    }
  }

  private replyOk(reqId: number, payload: unknown): void {
    emitEvent({
      type: "command_response",
      req_id: reqId,
      ok: true,
      payload,
      error: null,
    });
  }

  private replyErr(reqId: number, err: unknown): void {
    emitEvent({
      type: "command_response",
      req_id: reqId,
      ok: false,
      payload: null,
      error: String(err),
    });
  }
}

function mapModifiers(m: Modifiers): Array<"shift" | "control" | "alt" | "meta"> {
  const out: Array<"shift" | "control" | "alt" | "meta"> = [];
  if (m.shift) out.push("shift");
  if (m.ctrl) out.push("control");
  if (m.alt) out.push("alt");
  if (m.meta) out.push("meta");
  return out;
}

function mapKeyCode(code: KeyCode): string | null {
  switch (code.type) {
    case "char":
      return code.value;
    case "space":
      return "space";
    case "enter":
      return "return";
    case "escape":
      return "escape";
    case "backspace":
      return "backspace";
    case "tab":
    case "back_tab":
      return "tab";
    case "delete":
      return "delete";
    case "insert":
      return "insert";
    case "home":
      return "home";
    case "end":
      return "end";
    case "page_up":
      return "pageup";
    case "page_down":
      return "pagedown";
    case "left":
      return "left";
    case "right":
      return "right";
    case "up":
      return "up";
    case "down":
      return "down";
    case "f":
      return `F${code.value}`;
  }
}
