import type { Session } from "electron";
import type { DocumentPolicy } from "./protocol";

const DEFAULT_BLOCKED_DOMAINS = [
  "doubleclick.net",
  "googlesyndication.com",
  "googleadservices.com",
  "adservice.google.com",
  "google-analytics.com",
  "googletagmanager.com",
  "connect.facebook.net",
  "scorecardresearch.com",
  "taboola.com",
  "outbrain.com",
  "ads.twitter.com",
  "analytics.tiktok.com",
  "hotjar.com",
  "mixpanel.com",
  "segment.io",
  "amplitude.com",
];

interface ContentsPolicy {
  baseBlocker: boolean;
  baseNoScript: boolean;
  blocker: boolean;
  noScript: boolean;
  requestId?: number;
  pending?: { url: string; policy: DocumentPolicy };
}

export class BlockerManager {
  constructor(private readonly policyFor: (url: string) => Promise<DocumentPolicy>) {}

  private blockedDomains = new Set<string>(DEFAULT_BLOCKED_DOMAINS);
  private customSubstrings: string[] = [];
  private uploads = new Map<number, number>();
  private hookedSessions = new WeakSet<Session>();
  private contents = new Map<number, ContentsPolicy>();

  setRules(rules: string[]): void {
    this.blockedDomains = new Set(DEFAULT_BLOCKED_DOMAINS);
    this.customSubstrings = [];
    for (const raw of rules) {
      const rule = raw.trim();
      if (!rule || rule.startsWith("!") || rule.startsWith("#")) continue;
      if (rule.startsWith("||") && rule.endsWith("^")) {
        const host = rule.slice(2, -1).toLowerCase();
        if (host) this.blockedDomains.add(host);
      } else {
        this.customSubstrings.push(rule.toLowerCase());
      }
    }
  }

  register(id: number, blocker: boolean, noScript: boolean): void {
    this.contents.set(id, { baseBlocker: blocker, baseNoScript: noScript, blocker, noScript });
  }

  setBlockerEnabled(id: number, enabled: boolean): void {
    const state = this.contents.get(id);
    if (state) state.baseBlocker = state.blocker = enabled;
  }

  setNoScript(id: number, enabled: boolean): void {
    const state = this.contents.get(id);
    if (state) state.baseNoScript = state.noScript = enabled;
  }

  takeDocumentScripts(id: number, url: string): DocumentPolicy | null {
    const state = this.contents.get(id);
    if (!state?.pending || state.pending.url !== url.split("#")[0]) return null;
    const { policy } = state.pending;
    state.pending = undefined;
    return policy;
  }

  hasUpload(webContentsId: number): boolean {
    for (const owner of this.uploads.values()) {
      if (owner === webContentsId) return true;
    }
    return false;
  }

  clearWebContents(webContentsId: number): void {
    for (const [id, owner] of this.uploads) {
      if (owner === webContentsId) this.uploads.delete(id);
    }
    this.contents.delete(webContentsId);
  }

  ensureAttached(sess: Session): void {
    if (this.hookedSessions.has(sess)) return;
    this.hookedSessions.add(sess);

    sess.webRequest.onBeforeRequest(async (details, callback) => {
      // Pause each main request (including redirects) until its own policy is
      // installed. A failed lookup must not silently allow scripts to run.
      const id = details.webContentsId;
      const state = id === undefined ? undefined : this.contents.get(id);
      let blocker = state?.blocker;
      if (state && id !== undefined && details.resourceType === "mainFrame" && !details.url.startsWith("devtools:")) {
        state.requestId = details.id;
        state.pending = undefined;
        try {
          const url = details.url.split("#")[0];
          const policy = await this.policyFor(url);
          if (this.contents.get(id) !== state || state.requestId !== details.id) {
            callback({ cancel: true });
            return;
          }
          blocker = policy.blocker ?? state.baseBlocker;
          state.pending = { url, policy };
        } catch (err) {
          process.stderr.write(`[sunami-engine] document policy failed: ${String(err)}\n`);
          callback({ cancel: true });
          return;
        }
      }
      if (
        state?.noScript &&
        details.resourceType === "script"
      ) {
        callback({ cancel: true });
        return;
      }

      if (blocker && this.matchesBlocker(details.url)) {
        callback({ cancel: true });
        return;
      }

      if (details.webContentsId !== undefined && details.uploadData?.length) {
        this.uploads.set(details.id, details.webContentsId);
      }
      callback({});
    });
    sess.webRequest.onCompleted(details => { this.uploads.delete(details.id); });
    sess.webRequest.onErrorOccurred(details => {
      this.uploads.delete(details.id);
      const state = details.webContentsId === undefined ? undefined : this.contents.get(details.webContentsId);
      if (state?.requestId === details.id) {
        state.pending = undefined;
        state.requestId = undefined;
      }
    });

    sess.webRequest.onHeadersReceived((details, callback) => {
      const state = details.webContentsId === undefined ? undefined : this.contents.get(details.webContentsId);
      // Chromium can start fetching scripts before preload runs. Install the
      // matching final response's policy before releasing its headers.
      if (details.resourceType === "mainFrame" && state?.requestId === details.id && state.pending
          && !(details.statusCode >= 300 && details.statusCode < 400 && details.statusCode !== 304)) {
        state.blocker = state.pending.policy.blocker ?? state.baseBlocker;
        state.noScript = state.pending.policy.no_script ?? state.baseNoScript;
      }
      if (state?.noScript && (details.resourceType === "mainFrame" || details.resourceType === "subFrame")) {
        const headers = { ...(details.responseHeaders ?? {}) };
        const key = Object.keys(headers).find(k => k.toLowerCase() === "content-security-policy")
          ?? "Content-Security-Policy";
        headers[key] = [...(headers[key] ?? []), "script-src 'none';"];
        callback({ responseHeaders: headers });
        return;
      }
      callback({});
    });
  }

  private matchesBlocker(rawUrl: string): boolean {
    let host = "";
    try {
      host = new URL(rawUrl).hostname.toLowerCase();
    } catch {
      return false;
    }
    for (const domain of this.blockedDomains) {
      if (host === domain || host.endsWith(`.${domain}`)) {
        return true;
      }
    }
    const lower = rawUrl.toLowerCase();
    for (const pat of this.customSubstrings) {
      if (lower.includes(pat)) {
        return true;
      }
    }
    return false;
  }
}
