import type { Session } from "electron";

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

export class BlockerManager {
  private blockedDomains = new Set<string>(DEFAULT_BLOCKED_DOMAINS);
  private customSubstrings: string[] = [];
  private hookedSessions = new WeakSet<Session>();
  private enabledPartitions = new Set<string>();
  private noScriptWebContents = new Set<number>();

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

  setBlockerEnabled(partition: string, enabled: boolean): void {
    if (enabled) {
      this.enabledPartitions.add(partition);
    } else {
      this.enabledPartitions.delete(partition);
    }
  }

  setNoScript(webContentsId: number, enabled: boolean): void {
    if (enabled) {
      this.noScriptWebContents.add(webContentsId);
    } else {
      this.noScriptWebContents.delete(webContentsId);
    }
  }

  clearWebContents(webContentsId: number): void {
    this.noScriptWebContents.delete(webContentsId);
  }

  ensureAttached(sess: Session, partition: string): void {
    if (this.hookedSessions.has(sess)) return;
    this.hookedSessions.add(sess);

    sess.webRequest.onBeforeRequest((details, callback) => {
      if (
        details.webContentsId !== undefined &&
        this.noScriptWebContents.has(details.webContentsId) &&
        details.resourceType === "script"
      ) {
        callback({ cancel: true });
        return;
      }

      if (this.enabledPartitions.has(partition) && this.matchesBlocker(details.url)) {
        callback({ cancel: true });
        return;
      }

      callback({});
    });

    sess.webRequest.onHeadersReceived((details, callback) => {
      if (
        details.webContentsId !== undefined &&
        this.noScriptWebContents.has(details.webContentsId) &&
        (details.resourceType === "mainFrame" || details.resourceType === "subFrame")
      ) {
        const headers = { ...(details.responseHeaders ?? {}) };
        headers["Content-Security-Policy"] = ["script-src 'none';"];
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
