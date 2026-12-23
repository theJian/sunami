import { contextBridge, ipcRenderer, webFrame } from "electron";
import type { DocumentPolicy } from "./protocol";

// The browser prepared this batch before allowing the main request to proceed.
// Keep the start hook synchronous with preload and the end hook in this document.
if (process.isMainFrame && location.href !== "about:blank") {
  const scripts = ipcRenderer.sendSync("sunami:document-scripts") as DocumentPolicy | null;
  if (scripts) {
    const run = (code: string) => {
      void webFrame.executeJavaScript(code).catch(err => console.error("UserScript failed", err));
    };
    scripts.start_scripts.forEach(run);
    window.addEventListener("load", () => scripts.end_scripts.forEach(run), { once: true });
  }
}

try {
  contextBridge.executeInMainWorld({
    func: (promptImpl: (message: string, defaultValue: string) => string | null) => {
      window.prompt = function prompt(message?: string, defaultValue?: string): string | null {
        return promptImpl(
          message === undefined ? "" : String(message),
          defaultValue === undefined ? "" : String(defaultValue)
        );
      };
    },
    args: [
      (message: string, defaultValue: string): string | null => {
        const res = ipcRenderer.sendSync("sunami:js-prompt", {
          message: typeof message === "string" ? message : "",
          defaultText: typeof defaultValue === "string" ? defaultValue : "",
        });
        return typeof res === "string" ? res : null;
      },
    ],
  });
} catch {
  // Ignore on restricted internal origins if contextBridge is unavailable.
}

interface HintRecord {
  hint_id: number;
  code: string;
  text: string;
  url: string;
  tag: string;
  rect: { x: number; y: number; width: number; height: number };
}

let hintOverlayHost: HTMLElement | null = null;
const hintElements = new Map<number, HTMLElement>();
const hintBadges = new Map<number, HTMLElement>();
let dirtyForm = false;
let lastEditableState: boolean | null = null;

function isEditableNode(el: EventTarget | null): { editable: boolean; tag: string } {
  const htmlEl = el as HTMLElement | null;
  if (!htmlEl || typeof htmlEl.tagName !== "string") {
    return { editable: false, tag: "" };
  }
  const tag = htmlEl.tagName.toLowerCase();
  if (htmlEl.isContentEditable) {
    return { editable: true, tag };
  }
  if (tag === "textarea" || tag === "select") {
    return { editable: true, tag };
  }
  if (tag === "input") {
    const inputType = ((htmlEl as HTMLInputElement).type || "text").toLowerCase();
    const nonText = new Set(["button", "checkbox", "radio", "submit", "reset", "file", "image"]);
    return { editable: !nonText.has(inputType), tag };
  }
  if (htmlEl.getAttribute?.("role") === "textbox") {
    return { editable: true, tag };
  }
  return { editable: false, tag };
}

function deepActiveElement(root: Document | ShadowRoot): Element | null {
  let active = root.activeElement;
  while (active && (active as HTMLElement).shadowRoot?.activeElement) {
    active = (active as HTMLElement).shadowRoot!.activeElement;
  }
  return active;
}

function syncEditableState(ev?: Event): void {
  let state = { editable: false, tag: "" };
  const path = ev?.composedPath?.() ?? [];
  for (const node of path) {
    const check = isEditableNode(node);
    if (check.editable) {
      state = check;
      break;
    }
  }
  if (!state.editable) {
    const active = deepActiveElement(document);
    state = isEditableNode(active);
  }
  if (lastEditableState !== state.editable) {
    lastEditableState = state.editable;
    ipcRenderer.send("sunami:editable-focus", {
      isEditable: state.editable,
      tag: state.tag,
    });
  }
}

window.addEventListener("focusin", (ev) => syncEditableState(ev), true);
window.addEventListener("focusout", () => setTimeout(() => syncEditableState(), 0), true);
window.addEventListener("mousedown", () => setTimeout(() => syncEditableState(), 0), true);
window.addEventListener("mouseup", () => setTimeout(() => syncEditableState(), 0), true);
window.addEventListener("keydown", () => setTimeout(() => syncEditableState(), 0), true);

window.addEventListener(
  "input",
  (ev) => {
    const target = ev.target;
    if (isEditableNode(target).editable) {
      dirtyForm = true;
    }
  },
  true
);

function generateCodes(count: number, chars: string): string[] {
  const alphabet = chars.length >= 2 ? chars : "asdfjklgh";
  if (count === 0) return [];
  const base = alphabet.length;
  let len = 1;
  while (Math.pow(base, len) < count) {
    len += 1;
  }
  const codes: string[] = [];
  for (let i = 0; i < count; i++) {
    let n = i;
    let code = "";
    for (let d = 0; d < len; d++) {
      code = alphabet[n % base] + code;
      n = Math.floor(n / base);
    }
    codes.push(code);
  }
  return codes;
}

function collectInteractiveElements(root: Document | ShadowRoot, out: HTMLElement[]): void {
  const selector = [
    "a[href]",
    "button",
    "input",
    "select",
    "textarea",
    "[role='button']",
    "[role='link']",
    "[tabindex]",
    "[onclick]",
  ].join(",");

  const nodes = root.querySelectorAll<HTMLElement>(selector);
  for (const el of nodes) {
    out.push(el);
  }

  const all = root.querySelectorAll<HTMLElement>("*");
  for (const el of all) {
    if (el.shadowRoot && el.id !== "sunami-hint-host") {
      collectInteractiveElements(el.shadowRoot, out);
    }
  }
}

function clearHints(): void {
  hintElements.clear();
  hintBadges.clear();
  if (hintOverlayHost) {
    hintOverlayHost.remove();
    hintOverlayHost = null;
  }
}

function queryHints(chars: string): HintRecord[] {
  clearHints();
  const candidates: HTMLElement[] = [];
  collectInteractiveElements(document, candidates);

  const vw = window.innerWidth;
  const vh = window.innerHeight;
  const visible: { el: HTMLElement; rect: DOMRect }[] = [];
  const seen = new Set<HTMLElement>();

  for (const el of candidates) {
    if (seen.has(el)) continue;
    seen.add(el);
    const style = window.getComputedStyle(el);
    if (style.display === "none" || style.visibility === "hidden" || style.opacity === "0") {
      continue;
    }
    const r = el.getBoundingClientRect();
    if (r.width < 2 || r.height < 2) continue;
    if (r.bottom < 0 || r.right < 0 || r.top > vh || r.left > vw) continue;
    visible.push({ el, rect: r });
  }

  const codes = generateCodes(visible.length, chars);
  const host = document.createElement("div");
  host.id = "sunami-hint-host";
  host.style.cssText =
    "position:fixed;inset:0;pointer-events:none;z-index:2147483647;margin:0;padding:0;";
  const shadow = host.attachShadow({ mode: "open" });
  const container = document.createElement("div");
  shadow.appendChild(container);
  document.documentElement.appendChild(host);
  hintOverlayHost = host;

  const records: HintRecord[] = [];
  visible.forEach(({ el, rect }, idx) => {
    const hintId = idx + 1;
    const code = codes[idx];
    hintElements.set(hintId, el);

    const badge = document.createElement("span");
    badge.textContent = code.toUpperCase();
    badge.style.cssText = [
      "position:fixed",
      `left:${Math.max(0, Math.round(rect.left))}px`,
      `top:${Math.max(0, Math.round(rect.top))}px`,
      "background:#ffcb47",
      "color:#111111",
      "border:1px solid #111111",
      "border-radius:2px",
      "padding:0 3px",
      "font:bold 11px/14px monospace",
      "box-shadow:0 1px 2px rgba(0,0,0,0.45)",
      "pointer-events:none",
    ].join(";");
    container.appendChild(badge);
    hintBadges.set(hintId, badge);

    const text = (el.innerText || el.getAttribute("aria-label") || el.getAttribute("title") || "")
      .replace(/\s+/g, " ")
      .trim()
      .slice(0, 140);
    const url = (el as HTMLAnchorElement).href || el.getAttribute("href") || "";
    records.push({
      hint_id: hintId,
      code,
      text,
      url,
      tag: el.tagName.toLowerCase(),
      rect: {
        x: Math.max(0, Math.round(rect.left)),
        y: Math.max(0, Math.round(rect.top)),
        width: Math.round(rect.width),
        height: Math.round(rect.height),
      },
    });
  });

  return records;
}

// executeJavaScript waits for the page to finish loading. Scroll as soon as it has layout.
ipcRenderer.on("sunami:scroll-by", (_ev, dx: number, dy: number) => {
  // Page-defined smooth scrolling can restart on each key repeat and lose most of the distance.
  window.scrollBy({ left: dx, top: dy, behavior: "instant" });
});

ipcRenderer.on("sunami:scroll-to-y", (_ev, y: number) => {
  window.scrollTo(0, y);
});

ipcRenderer.on("sunami:query-hints", (_ev, msg: { reqId: number; chars: string }) => {
  const hints = queryHints(msg.chars);
  ipcRenderer.send("sunami:reply", { reqId: msg.reqId, ok: true, payload: { hints } });
});

ipcRenderer.on("sunami:filter-hints", (_ev, msg: { matchingIds: number[] }) => {
  const keep = new Set(msg.matchingIds);
  for (const [id, badge] of hintBadges.entries()) {
    badge.style.opacity = keep.has(id) ? "1" : "0.18";
  }
});

ipcRenderer.on("sunami:clear-hints", () => {
  clearHints();
});

ipcRenderer.on("sunami:click-hint", (_ev, msg: { hintId: number; newTab: boolean }) => {
  const el = hintElements.get(msg.hintId);
  if (!el) return;
  const href = (el as HTMLAnchorElement).href;
  if (msg.newTab && href) {
    ipcRenderer.send("sunami:open-new-tab", { url: href });
    return;
  }
  el.focus({ preventScroll: true });
  el.click();
});

ipcRenderer.on("sunami:focus-hint-if-editable", (_ev, msg: { hintId: number }) => {
  const el = hintElements.get(msg.hintId);
  if (!el) return;
  const check = isEditableNode(el);
  if (check.editable) {
    if (deepActiveElement(document) !== el) {
      el.focus({ preventScroll: true });
    }
    lastEditableState = true;
    ipcRenderer.send("sunami:editable-focus", {
      isEditable: true,
      tag: check.tag,
    });
  }
});

function readShadowSelection(root: Document | ShadowRoot): string {
  const all = root.querySelectorAll<HTMLElement>("*");
  for (const el of all) {
    const sr = el.shadowRoot;
    if (!sr || el.id === "sunami-hint-host") continue;
    const sel = (sr as ShadowRoot & { getSelection?: () => Selection | null })
      .getSelection?.()
      ?.toString();
    if (sel) return sel;
    const nested = readShadowSelection(sr);
    if (nested) return nested;
  }
  return "";
}

function readSelectionText(win: Window): string {
  const active = deepActiveElement(win.document);
  if (active && typeof (active as HTMLElement).tagName === "string") {
    const tag = (active as HTMLElement).tagName.toLowerCase();
    const isPassword =
      tag === "input" && ((active as HTMLInputElement).type || "text").toLowerCase() === "password";
    if (tag === "textarea" || (tag === "input" && !isPassword)) {
      const field = active as HTMLInputElement | HTMLTextAreaElement;
      if (
        typeof field.selectionStart === "number" &&
        typeof field.selectionEnd === "number" &&
        field.selectionStart !== field.selectionEnd
      ) {
        return String(field.value || "").slice(field.selectionStart, field.selectionEnd);
      }
    } else if (tag === "iframe") {
      try {
        const frameWin = (active as HTMLIFrameElement).contentWindow;
        if (frameWin) {
          const nested = readSelectionText(frameWin);
          if (nested) return nested;
        }
      } catch {
        // Cross-origin iframe; handled by the main process via WebFrameMain.
      }
    }
  }
  const docSel = win.getSelection()?.toString() ?? "";
  if (docSel) return docSel;
  return readShadowSelection(win.document);
}

ipcRenderer.on("sunami:query-selection", (_ev, msg: { reqId: number }) => {
  ipcRenderer.send("sunami:reply", {
    reqId: msg.reqId,
    ok: true,
    payload: { text: readSelectionText(window) },
  });
});

ipcRenderer.on("sunami:query-headings", (_ev, msg: { reqId: number }) => {
  const headings = Array.from(document.querySelectorAll<HTMLElement>("h1,h2,h3,h4,h5,h6")).map(
    (el) => {
      const rect = el.getBoundingClientRect();
      return {
        level: Number(el.tagName.slice(1)) || 1,
        text: (el.innerText || "").replace(/\s+/g, " ").trim().slice(0, 140),
        id: el.id || "",
        y_px: Math.max(0, rect.top + window.scrollY),
      };
    }
  );
  ipcRenderer.send("sunami:reply", { reqId: msg.reqId, ok: true, payload: { headings } });
});

ipcRenderer.on("sunami:extract-reader", (_ev, msg: { reqId: number }) => {
  const title = document.title || "";
  const authorMeta = document.querySelector("meta[name='author']")?.getAttribute("content") || "";
  const root =
    document.querySelector("article") ||
    document.querySelector("main") ||
    document.querySelector("[role='main']") ||
    document.body;
  const clone = root.cloneNode(true) as HTMLElement;
  for (const bad of clone.querySelectorAll("script,style,nav,aside,footer,iframe,noscript")) {
    bad.remove();
  }
  ipcRenderer.send("sunami:reply", {
    reqId: msg.reqId,
    ok: true,
    payload: {
      title,
      byline: authorMeta,
      html: clone.innerHTML,
    },
  });
});

ipcRenderer.on("sunami:query-dirty-form", (_ev, msg: { reqId: number }) => {
  ipcRenderer.send("sunami:reply", {
    reqId: msg.reqId,
    ok: true,
    payload: { dirtyForm },
  });
});
