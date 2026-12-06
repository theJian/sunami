import type { Session } from "electron";
import type { ProxyConfig } from "./protocol";

export async function applyPartitionProxy(sess: Session, config: ProxyConfig): Promise<void> {
  await sess.setProxy({
    mode: config.mode,
    proxyRules: config.proxy_rules || undefined,
    proxyBypassRules: config.proxy_bypass_rules || undefined,
  });
}
