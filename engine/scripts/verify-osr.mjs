import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import * as fs from "node:fs";
import * as http from "node:http";
import * as net from "node:net";
import * as os from "node:os";
import * as path from "node:path";
import * as readline from "node:readline";
import { createRequire } from "node:module";

const require = createRequire(import.meta.url);
const engineDir = path.resolve(import.meta.dirname, "..");
const addon = require(path.join(engineDir, "native/iosurface_shm.node"));

function findFreePort() {
  return new Promise((resolve, reject) => {
    const s = net.createServer();
    s.listen(0, "127.0.0.1", () => {
      const addr = s.address();
      const port = typeof addr === "object" && addr ? addr.port : 0;
      s.close(() => resolve(port));
    });
    s.on("error", reject);
  });
}

function startTestHttpServer() {
  const seenRequests = [];
  let downloadAttempts = 0;
  const server = http.createServer((req, res) => {
    seenRequests.push(req.url);
    if (req.url === "/blocked-ad.js") {
      res.writeHead(200, { "content-type": "application/javascript" });
      res.end("window.__AD_LOADED = true;");
      return;
    }
    if (req.url === "/fixture-upload") {
      req.resume();
      setTimeout(() => res.end("received"), 500);
      return;
    }
    if (req.url === "/fixture-download") {
      res.writeHead(200, { "content-type": "application/octet-stream", "content-length": 12,
        "x-content-type-options": "nosniff",
        "content-disposition": 'attachment; filename="sunami-fixture.txt"' });
      res.write("hello ");
      // Keep the first transfer open until cancelled. Only the retry should finish.
      if (++downloadAttempts > 1) res.end("world!");
      return;
    }
    if (req.url?.startsWith("/sign-in?")) {
      res.writeHead(200, { "content-type": "text/html" });
      res.end("<script>opener.postMessage({id: location.search, cookie: document.cookie}, location.origin)</script>");
      return;
    }
    if (req.url === "/request-location") {
      res.writeHead(200, { "content-type": "text/html" });
      res.end("<script>navigator.geolocation.getCurrentPosition(() => {}, () => {})</script>");
      return;
    }
    if (req.url === "/plain") {
      res.writeHead(200, { "content-type": "text/html" });
      res.end("<!doctype html><html><body style='margin:0;background:#22aa44'><h1>CPU Fallback</h1></body></html>");
      return;
    }
    if (req.url === "/noscript") {
      res.writeHead(200, { "content-type": "text/html" });
      res.end("<!doctype html><html><body><script>window.__NS_RAN = true;</script><p>NoScript</p></body></html>");
      return;
    }
    if (req.url === "/proxied") {
      res.writeHead(200, { "content-type": "text/html" });
      res.end("<!doctype html><html><body style='background:#112233'><h1>Proxied OK</h1></body></html>");
      return;
    }
    res.writeHead(200, { "content-type": "text/html" });
    res.end(`<!doctype html>
<html>
<head><title>Sunami OSR Test</title></head>
<body style="margin:0;background:rgb(255, 64, 32);">
  <a href="/proxied">Next Page</a>
  <input id="box" type="text" />
  <input id="up" type="file" />
  <script src="/blocked-ad.js"></script>
</body>
</html>`);
  });

  return new Promise((resolve) => {
    server.listen(0, "127.0.0.1", () => {
      const addr = server.address();
      resolve({ server, port: addr.port, seenRequests });
    });
  });
}

function startMockSocks5Server() {
  const connectedTargets = [];
  const server = net.createServer((client) => {
    let stage = 0;
    let buf = Buffer.alloc(0);
    client.on("data", (chunk) => {
      buf = Buffer.concat([buf, chunk]);
      if (stage === 0) {
        if (buf.length < 2) return;
        const nmethods = buf[1];
        if (buf.length < 2 + nmethods) return;
        buf = buf.subarray(2 + nmethods);
        stage = 1;
        client.write(Buffer.from([0x05, 0x00]));
      }
      if (stage === 1 && buf.length >= 4) {
        const atyp = buf[3];
        let host = "";
        let offset = 4;
        if (atyp === 1) {
          if (buf.length < offset + 6) return;
          host = `${buf[4]}.${buf[5]}.${buf[6]}.${buf[7]}`;
          offset += 4;
        } else if (atyp === 3) {
          const len = buf[4];
          if (buf.length < 5 + len + 2) return;
          host = buf.subarray(5, 5 + len).toString("utf8");
          offset = 5 + len;
        } else if (atyp === 4) {
          if (buf.length < offset + 18) return;
          host = "::1";
          offset += 16;
        }
        const port = buf.readUInt16BE(offset);
        const rest = buf.subarray(offset + 2);
        stage = 2;
        connectedTargets.push(`${host}:${port}`);

        const upstream = net.connect(port, host, () => {
          client.write(Buffer.from([0x05, 0x00, 0x00, 0x01, 127, 0, 0, 1, 0, 0]));
          if (rest.length > 0) upstream.write(rest);
          client.pipe(upstream);
          upstream.pipe(client);
        });
        upstream.on("error", () => client.destroy());
      }
    });
    client.on("error", () => {});
  });

  return new Promise((resolve) => {
    server.listen(0, "127.0.0.1", () => {
      const addr = server.address();
      resolve({ server, port: addr.port, connectedTargets });
    });
  });
}

async function main() {
  const { server: httpSrv, port: httpPort, seenRequests } = await startTestHttpServer();
  const { server: socksSrv, port: socksPort, connectedTargets } = await startMockSocks5Server();
  const debugPort = await findFreePort();
  const tempUpload = path.join(os.tmpdir(), `sunami-upload-${process.pid}.txt`);
  fs.writeFileSync(tempUpload, "sunami upload payload");

  const electronBin = path.join(
    engineDir,
    "node_modules/electron/dist/Electron.app/Contents/MacOS/Electron"
  );
  const fixtureHome = fs.mkdtempSync(path.join(os.tmpdir(), "sunami-download-"));
  fs.mkdirSync(path.join(fixtureHome, "Downloads"));
  const worker = spawn(
    electronBin,
    [
      path.join(engineDir, "scripts/verify-osr-worker.cjs"),
      `--remote-debugging-port=${debugPort}`,
      "--remote-debugging-address=127.0.0.1",
      "--use-fake-device-for-media-stream",
    ],
    {
      cwd: engineDir,
      env: { ...process.env, HOME: fixtureHome },
      stdio: ["pipe", "pipe", "pipe"],
    }
  );

  const events = [];
  const waiters = [];
  let holdFrames = true;
  const acknowledgeFrame = ev => send({
    type: "frame_consumed", buffer_id: ev.buffer_id, runtime_gen: ev.runtime_gen, seq: ev.seq,
  });
  const rl = readline.createInterface({ input: worker.stdout });
  rl.on("line", (line) => {
    if (!line.trim()) return;
    const ev = JSON.parse(line);
    if (ev.type === "frame_ready" && !holdFrames) acknowledgeFrame(ev);
    if (ev.type === "document_policy_requested") {
      send({ type: "respond_document_policy", req_id: ev.req_id,
        policy: { blocker: null, no_script: null, start_scripts: [], end_scripts: [] } });
    }
    events.push(ev);
    for (let i = waiters.length - 1; i >= 0; i--) {
      const w = waiters[i];
      if (w.pred(ev)) {
        waiters.splice(i, 1);
        clearTimeout(w.timer);
        w.resolve(ev);
      }
    }
  });

  let stderrBuf = "";
  worker.stderr.on("data", (d) => {
    stderrBuf += d.toString();
  });

  const waitFor = (pred, label, timeoutMs = 10000) => {
    const existing = events.find(pred);
    if (existing) return Promise.resolve(existing);
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        const recent = events.filter((e) => e.type !== "frame_ready").slice(-15);
        reject(new Error(`Timed out waiting for ${label}. recent=${JSON.stringify(recent)} stderr=${stderrBuf}`));
      }, timeoutMs);
      waiters.push({ pred, resolve, timer });
    });
  };

  let reqId = 1;
  const send = (obj) => {
    worker.stdin.write(`${JSON.stringify(obj)}\n`);
  };
  const rpc = async (obj, label) => {
    const id = reqId++;
    send({ ...obj, req_id: id });
    const res = await waitFor(
      (e) => e.type === "command_response" && e.req_id === id,
      label
    );
    assert.equal(res.ok, true, `${label} failed: ${res.error}`);
    return res.payload;
  };

  try {
    const ready = await waitFor((e) => e.type === "engine_ready", "engine_ready");
    assert.equal(ready.debug_port, debugPort);
    assert.ok(typeof ready.display_scale === "number" && ready.display_scale > 0, `bad display_scale: ${ready.display_scale}`);
    console.log(`[1/6] engine_ready pid=${ready.pid} debug_port=${ready.debug_port} display_scale=${ready.display_scale}`);

    // Blocker rules before loading main page.
    send({ type: "update_blocker_rules", rules: ["blocked-ad.js"] });

    // Gate 1a: Create GPU OSR (IOSurface) runtime.
    await rpc(
      {
        type: "create_runtime",
        buffer_id: 1,
        runtime_gen: 1,
        partition: "persist:test_main",
        url: `http://127.0.0.1:${httpPort}/`,
        viewport: { width_px: 800, height_px: 600, dpr: 2.0 },
        user_agent: null,
        gpu_osr: true,
        max_fps: 60,
        blocker_enabled: true,
        no_script_enabled: false,
      },
      "create_runtime gpu"
    );

    await waitFor(
      (e) => e.type === "load_state_changed" && e.buffer_id === 1 && !e.loading,
      "main GPU page load finish"
    );

    // Wait for first frame and verify exact physical pixel dimensions + subsequent paints.
    const firstFrame = await waitFor(
      (e) => e.type === "frame_ready" && e.buffer_id === 1 && e.width_px === 800 && e.height_px === 600,
      "first GPU frame at exact 800x600"
    );
    assert.equal(firstFrame.width_px, 800);
    assert.equal(firstFrame.height_px, 600);
    assert.equal(firstFrame.byte_len, 800 * 600 * 4);
    // Withhold acknowledgements during repeated paints. Commands must still
    // complete, and the worker must stop copying after two outstanding frames.
    for (let i = 0; i < 6; i++) {
      await rpc(
        {
          type: "execute_script",
          buffer_id: 1,
          runtime_gen: 1,
          js: `document.body.style.background = 'rgb(255, ${60 + i}, 32)';`,
        },
        `repaint ${i}`
      );
      await new Promise((r) => setTimeout(r, 30));
    }
    const held = events.filter(e => e.type === "frame_ready" && e.buffer_id === 1);
    assert.equal(held.length, 2, "GPU frames pending daemon consumption");
    holdFrames = false;
    held.forEach(acknowledgeFrame);
    const recovered = await waitFor(
      e => e.type === "frame_ready" && e.buffer_id === 1 && e.seq > held[1].seq,
      "full paint after daemon resumes"
    );
    assert.equal(recovered.dirty_rect, null);
    const gpuFrames = events.filter((e) => e.type === "frame_ready" && e.buffer_id === 1);
    for (const f of gpuFrames) addon.unlinkShm(f.shm_name);
    assert.ok(gpuFrames.length >= 2, `expected multiple GPU frames, got ${gpuFrames.length}`);
    console.log(`[1/6] GPU IOSurface OSR produced ${gpuFrames.length} frames cleanly (${firstFrame.width_px}x${firstFrame.height_px})`);

    // Gate 1b: CPU NativeImage fallback.
    await rpc(
      {
        type: "create_runtime",
        buffer_id: 2,
        runtime_gen: 1,
        partition: "persist:test_cpu",
        url: `http://127.0.0.1:${httpPort}/plain`,
        viewport: { width_px: 640, height_px: 480, dpr: 1.0 },
        user_agent: "SunamiVerifyUA/1.0",
        gpu_osr: false,
        max_fps: 60,
        blocker_enabled: false,
        no_script_enabled: false,
      },
      "create_runtime cpu fallback"
    );
    await waitFor(
      (e) => e.type === "load_state_changed" && e.buffer_id === 2 && !e.loading,
      "CPU fallback page load finish"
    );
    const cpuFrame = await waitFor(
      (e) => e.type === "frame_ready" && e.buffer_id === 2 && e.width_px === 640 && e.height_px === 480,
      "CPU NativeImage frame at exact 640x480"
    );
    assert.equal(cpuFrame.width_px, 640);
    assert.equal(cpuFrame.height_px, 480);
    assert.equal(cpuFrame.byte_len, 640 * 480 * 4);
    addon.unlinkShm(cpuFrame.shm_name);
    console.log(`[2/6] NativeImage fallback frame verified (${cpuFrame.width_px}x${cpuFrame.height_px})`);

    // Gate 2: Default Electron UA + custom UA override + Gate 3: Blocker & No-Script.
    const ua = await rpc(
      {
        type: "execute_script",
        buffer_id: 1,
        runtime_gen: 1,
        js: "navigator.userAgent",
      },
      "read UA"
    );
    assert.ok(typeof ua === "string" && ua.includes("Chrome/") && ua.includes("Electron/"), `bad default UA: ${ua}`);
    const customUa = await rpc(
      {
        type: "execute_script",
        buffer_id: 2,
        runtime_gen: 1,
        js: "navigator.userAgent",
      },
      "read custom UA"
    );
    assert.equal(customUa, "SunamiVerifyUA/1.0");
    assert.ok(!seenRequests.includes("/blocked-ad.js"), "blocker failed to cancel /blocked-ad.js");

    await rpc(
      {
        type: "create_runtime",
        buffer_id: 3,
        runtime_gen: 1,
        partition: "persist:test_ns",
        url: `http://127.0.0.1:${httpPort}/noscript`,
        viewport: { width_px: 640, height_px: 480, dpr: 1.0 },
        user_agent: null,
        gpu_osr: true,
        max_fps: 60,
        blocker_enabled: false,
        no_script_enabled: true,
      },
      "create_runtime noscript"
    );
    await waitFor(
      (e) => e.type === "load_state_changed" && e.buffer_id === 3 && !e.loading,
      "noscript load finish"
    );
    const nsRan = await rpc(
      {
        type: "execute_script",
        buffer_id: 3,
        runtime_gen: 1,
        js: "Boolean(window.__NS_RAN)",
      },
      "check noscript"
    );
    assert.equal(nsRan, false, "no-script-mode allowed inline script execution");
    console.log("[3/6] Clean UA, blocker-mode, and no-script-mode CSP verified");

    // Gate 4: Preload hints & editable focus.
    const hintsRes = await rpc(
      { type: "query_hints", buffer_id: 1, runtime_gen: 1, chars: "asdfjkl" },
      "query_hints"
    );
    assert.ok(Array.isArray(hintsRes.hints) && hintsRes.hints.length >= 2);
    const boxHint = hintsRes.hints.find((h) => h.tag === "input");
    assert.ok(boxHint, "missing input hint");
    send({ type: "click_hint", buffer_id: 1, runtime_gen: 1, hint_id: boxHint.hint_id, new_tab: false });
    const editEv = await waitFor(
      (e) => e.type === "editable_focus_changed" && e.buffer_id === 1 && e.is_editable,
      "editable_focus_changed"
    );
    assert.equal(editEv.is_editable, true);
    console.log(`[4/6] Preload hints (${hintsRes.hints.length}) and editable auto-insert focus verified`);

    // Gate 5: CDP JS confirm() dialog + FileChooser + DevTools target coexistence.
    const targetsRes = await rpc({ type: "list_devtools_targets" }, "list_devtools_targets");
    assert.ok(Array.isArray(targetsRes.targets) && targetsRes.targets.length >= 1);
    assert.ok(
      targetsRes.targets.every((t) => !t.devtools_frontend_url?.includes("127.0.0.1https://")),
      "malformed devtools_frontend_url"
    );

    assert.ok(targetsRes.targets.some(t => t.buffer_id === 1));
    const pane = { buffer_id: 8, runtime_gen: 1 };
    await rpc({ type: "create_devtools", ...pane, target_id: 1, target_gen: 1,
      viewport: { width_px: 800, height_px: 600, dpr: 2 }, gpu_osr: true, max_fps: 60,
    }, "inspect dialog owner");
    const page = { buffer_id: 1, runtime_gen: 1 };
    await rpc({ type: "execute_script", ...page, js: "window.pageOnly = true" }, "apply page script");
    await rpc({ type: "insert_css", ...page, css: ":root { --page-only: yes }" }, "apply page style");
    const readMarkers = owner => rpc({ type: "execute_script", ...owner,
      js: "[!!window.pageOnly, getComputedStyle(document.documentElement).getPropertyValue('--page-only').trim()]",
    }, "check page isolation");
    assert.deepEqual(await readMarkers(page), [true, "yes"]);
    assert.deepEqual(await readMarkers(pane), [false, ""]);

    async function checkConfirm(buffer_id, message, accept) {
      const scriptId = reqId++;
      send({ type: "execute_script", req_id: scriptId, buffer_id, runtime_gen: 1,
        js: `confirm(${JSON.stringify(message)})` });
      const dialog = await waitFor(e => e.type === "dialog_requested" && e.message === message, message);
      assert.equal(dialog.kind, "confirm");
      assert.equal(dialog.buffer_id, buffer_id);
      send({ type: "respond_dialog", req_id: dialog.req_id, accept, prompt_text: null });
      const result = await waitFor(e => e.type === "command_response" && e.req_id === scriptId, "dialog closed");
      assert.equal(result.payload, accept);
    }
    const focusStart = events.length;
    await rpc({ type: "execute_script", ...pane, js: `
      const probe = document.createElement("input");
      document.body.append(probe);
      probe.focus();
    ` }, "focus inspector editor");
    await waitFor(e => events.indexOf(e) >= focusStart && e.type === "editable_focus_changed" &&
      e.buffer_id === pane.buffer_id && e.is_editable, "inspector editor focus", 1500);
    const interactionStart = events.length;
    await checkConfirm(1, "Sunami?", true);
    const promptResult = rpc({ type: "execute_script", buffer_id: 1, runtime_gen: 1,
      js: "prompt('Inspector prompt')" }, "prompt result");
    const prompt = await waitFor(e => e.type === "dialog_requested" && e.kind === "prompt", "prompt");
    assert.equal(prompt.buffer_id, 1);
    send({ type: "respond_dialog", req_id: prompt.req_id, accept: true, prompt_text: "Alice" });
    assert.equal(await promptResult, "Alice");

    // File chooser upload via hint click on <input type="file">.
    const fileHints = await rpc(
      { type: "query_hints", buffer_id: 1, runtime_gen: 1, chars: "asdfjkl" },
      "query_hints for file"
    );
    const fileHint = fileHints.hints.find((h) => h.tag === "input" && h.hint_id !== boxHint.hint_id) ?? fileHints.hints[2];
    send({ type: "click_hint", buffer_id: 1, runtime_gen: 1, hint_id: fileHint.hint_id, new_tab: false });
    const fcEv = await waitFor(
      (e) => e.type === "file_chooser_requested" && e.buffer_id === 1,
      "file_chooser_requested"
    );
    send({ type: "respond_file_chooser", req_id: fcEv.req_id, files: [tempUpload] });
    await new Promise((r) => setTimeout(r, 100));
    const uploadedName = await rpc(
      {
        type: "execute_script",
        buffer_id: 1,
        runtime_gen: 1,
        js: "document.getElementById('up').files[0]?.name || ''",
      },
      "check uploaded filename"
    );
    assert.equal(uploadedName, path.basename(tempUpload));
    const interactions = events.slice(interactionStart);
    assert.deepEqual(interactions.filter(e => e.type === "dialog_requested").map(e => e.kind), ["confirm", "prompt"]);
    assert.equal(interactions.filter(e => e.type === "file_chooser_requested").length, 1);
    assert.deepEqual(await readMarkers(pane), [false, ""]);
    await rpc({ type: "destroy_runtime", ...pane }, "close DevTools");
    // Two views of the same URL must retain independent page and chooser ownership.
    await rpc({
      type: "create_runtime", buffer_id: 5, runtime_gen: 1, partition: "verify_duplicate",
      url: `http://127.0.0.1:${httpPort}/`,
      viewport: { width_px: 640, height_px: 480, dpr: 1 },
      user_agent: null, gpu_osr: false, max_fps: 10,
      blocker_enabled: false, no_script_enabled: false,
    }, "open duplicate URL");
    await waitFor(e => e.type === "load_state_changed" && e.buffer_id === 5 && !e.loading, "duplicate ready");
    for (const buffer_id of [1, 5]) {
      await checkConfirm(buffer_id, `Confirm view ${buffer_id}`, false);
      const prior = events.length;
      await rpc({ type: "execute_script", buffer_id, runtime_gen: 1,
        js: "document.querySelector('input[type=file]').click()" }, "open file picker");
      const chooser = await waitFor(e => events.indexOf(e) >= prior && e.type === "file_chooser_requested", "picker");
      assert.equal(chooser.buffer_id, buffer_id);
      send({ type: "respond_file_chooser", req_id: chooser.req_id, files: [] });
    }
    const popupSetup = await rpc({ type: "execute_script", buffer_id: 5, runtime_gen: 1, js:
      "document.cookie='fixture=shared'; window.completions=[]; addEventListener('message', e => completions.push(e.data));" +
      "window.childrenForTest = [window.open('/sign-in?first'), window.open('/sign-in?second')]; childrenForTest.every(Boolean)"
    }, "open simultaneous sign-in windows");
    assert.equal(popupSetup, true, "parent receives live window handles");

    for (const [index, name] of ["first", "second"].entries()) {
      const event = await waitFor(e => e.type === "open_popup_requested" && e.url.endsWith("?" + name), name);
      const child = 20 + index;
      await rpc({ type: "adopt_popup", popup_id: event.popup_id, buffer_id: child, runtime_gen: 1 }, "adopt child");
      const check = await rpc({ type: "execute_script", buffer_id: child, runtime_gen: 1,
        js: "[location.search,document.cookie,!!opener]" }, "inspect child");
      assert.deepEqual(check, ["?" + name, "fixture=shared", true]);
      await checkConfirm(child, `Confirm popup ${name}`, true);
      await rpc({ type: "execute_script", buffer_id: child, runtime_gen: 1,
        js: "setTimeout(() => window.close(), 10); true" }, "child closes itself");
      await waitFor(e => e.type === "popup_closed" && e.buffer_id === child, "closed child");
    }
    const completions = await rpc({ type: "execute_script", buffer_id: 5, runtime_gen: 1,
      js: "completions.map(e=>e.id).sort()" }, "check parent completions");
    assert.deepEqual(completions, ["?first", "?second"]);
    await rpc({ type: "execute_script", buffer_id: 5, runtime_gen: 1,
      js: "window.open('/sign-in?early').close(); true" }, "early close");
    const early = await waitFor(e => e.type === "open_popup_requested" && e.url.endsWith("?early"), "early popup");
    await assert.rejects(() => rpc({ type: "adopt_popup", popup_id: early.popup_id, buffer_id: 22,
      runtime_gen: 1 }, "adopt closed child"), /closed/);

    const embedded = await startTestHttpServer();
    try {
      const origin = `http://127.0.0.1:${embedded.port}`;
      await rpc({ type: "execute_script", buffer_id: 5, runtime_gen: 1,
        js: `const frame = document.createElement("iframe"); frame.allow = "geolocation";
             frame.src = "${origin}/request-location"; document.body.append(frame); true` }, "embed local frame");
      const permission = await waitFor(e => e.type === "permission_requested" && e.buffer_id === 5,
        "embedded permission");
      assert.equal(permission.origin, origin);
      assert.equal(permission.embedder, `http://127.0.0.1:${httpPort}`);
      send({ type: "respond_permission", req_id: permission.req_id, allow: false, remember: false });
    } finally {
      embedded.server.close();
    }
    const partition = "verify_duplicate";
    const marker = (buffer_id, js) => rpc({ type: "execute_script", buffer_id, runtime_gen: 1, js }, "private marker");
    const native = {
      type: "create_devtools", buffer_id: 30, runtime_gen: 1, target_id: 5, target_gen: 1,
      viewport: { width_px: 800, height_px: 600, dpr: 2 }, gpu_osr: true, max_fps: 60,
    };
    const inspectDOM = async expected => {
      const found = await marker(30, `(async () => {
        const SDK = await import("./core/sdk/sdk.js");
        for (let i = 0; i < 80; i++) {
          const target = SDK.TargetManager.TargetManager.instance().primaryPageTarget();
          const model = target?.model(SDK.DOMModel.DOMModel);
          const doc = await model?.requestDocument();
          if (doc && await model.querySelector(doc.id, ${JSON.stringify(expected)})) return true;
          await new Promise(resolve => setTimeout(resolve, 80));
        }
        return false;
      })()`);
      assert.equal(found, true, "DevTools DOM missing " + expected);
    };
    await marker(1, "document.body.id = 'first'");
    await marker(5, "document.body.id = 'second'");
    await assert.rejects(rpc({ ...native, target_gen: 2 }, "stale target"), /unavailable/i);
    await rpc(native, "attach native inspector");
    await assert.rejects(rpc({ ...native, buffer_id: 31 }, "duplicate"), /already/i);
    await inspectDOM("#second");
    const media = "matchMedia('(prefers-color-scheme: dark)').matches";
    const pageDark = await marker(5, media);
    const inspectorDark = () => marker(30, "document.documentElement.classList.contains('theme-with-dark-background')");
    const systemDark = await marker(30, media);
    assert.equal(await inspectorDark(), systemDark);
    const backgrounds = new Set();
    for (const dark of [true, false, !systemDark]) {
      await rpc({ type: "set_devtools_theme", buffer_id: 30, runtime_gen: 1, dark }, "set inspector theme");
      assert.equal(await inspectorDark(), dark);
      backgrounds.add(await marker(30, "getComputedStyle(document.body).backgroundColor"));
      assert.equal(await marker(5, media), pageDark);
    }
    assert.equal(backgrounds.size, 2, "DevTools background must actually change");
    await waitFor(e => e.type === "frame_ready" && e.buffer_id === 30, "inspector paint");
    send({ type: "navigate", buffer_id: 5, runtime_gen: 1, url: `http://127.0.0.1:${httpPort}/plain` });
    await inspectDOM("h1");
    await rpc({ type: "destroy_runtime", buffer_id: 30, runtime_gen: 1 }, "close inspector");
    await rpc({ ...native, runtime_gen: 2 }, "reopen inspector");
    await rpc({ type: "set_devtools_theme", buffer_id: 30, runtime_gen: 1, dark: !systemDark }, "stale theme");
    assert.equal(await rpc({ type: "execute_script", buffer_id: 30, runtime_gen: 2,
      js: "document.documentElement.classList.contains('theme-with-dark-background')" }, "system fallback"), systemDark);
    const openPrivate = async (buffer_id, block = false) => {
      const prior = events.length;
      await rpc({ type: "create_runtime", buffer_id, runtime_gen: 1, partition,
        url: `http://127.0.0.1:${httpPort}/`, viewport: { width_px: 320, height_px: 240, dpr: 1 },
        gpu_osr: false, max_fps: 10, user_agent: null, blocker_enabled: block, no_script_enabled: false
      }, "open shared private partition");
      await waitFor(e => events.indexOf(e) >= prior && e.type === "load_state_changed" &&
        e.buffer_id === buffer_id && !e.loading, "private page loaded");
    };
    await openPrivate(7, true);
    const blocked = buffer_id => marker(buffer_id, "fetch('/blocked-ad.js?probe', {cache:'no-store'}).then(()=>false,()=>true)");
    assert.equal(await blocked(5), false, "sibling retains its own filtering");
    assert.equal(await blocked(7), true);
    send({ type: "set_blocker_enabled", buffer_id: 7, runtime_gen: 1, enabled: false });
    assert.equal(await blocked(7), false);
    await rpc({ type: "destroy_runtime", buffer_id: 7, runtime_gen: 1 }, "sleep filtered buffer");
    await openPrivate(7, true);
    assert.equal(await blocked(7), true);
    assert.equal(await blocked(5), false);
    await rpc({ type: "destroy_runtime", buffer_id: 7, runtime_gen: 1 }, "close filtered buffer");
    await marker(5, "localStorage.setItem('marker', 'shared')");
    await openPrivate(6);
    assert.equal(await marker(6, "localStorage.marker"), "shared");
    await rpc({ type: "destroy_runtime", buffer_id: 6, runtime_gen: 1 }, "suspend sibling");
    await openPrivate(6);
    assert.equal(await marker(6, "localStorage.marker"), "shared");
    await rpc({ type: "destroy_runtime", buffer_id: 6, runtime_gen: 1 }, "close sibling");
    assert.equal(await marker(5, "localStorage.marker"), "shared");
    await rpc({ type: "destroy_runtime", buffer_id: 5, runtime_gen: 1 }, "close last runtime");
    await waitFor(e => e.type === "runtime_destroyed" && e.buffer_id === 30 && e.runtime_gen === 2, "paired teardown");
    await rpc({ type: "release_partition", partition }, "release final owner");
    await openPrivate(6);
    assert.equal(await marker(6, "localStorage.getItem('marker')"), null);
    await rpc({ type: "execute_script", buffer_id: 6, runtime_gen: 1,
      js: "location.assign('/fixture-download'); true" }, "start download");
    const transfer = await waitFor(e => e.type === "download_started" && e.buffer_id === 6, "transfer started");
    const readiness = () => rpc({ type: "query_sleep_readiness", buffer_id: 6, runtime_gen: 1 }, "sleep readiness");
    assert.equal((await readiness()).safe_to_sleep, false, "running download keeps buffer awake");
    await rpc({ type: "control_download", action: { kind: "cancel", id: transfer.download_id } }, "cancel transfer");
    await waitFor(e => e.type === "download_progress" && e.download_id === transfer.download_id &&
      e.state === "cancelled", "cancelled row");
    assert.equal(events.filter(e => e.type === "download_started" && e.url === transfer.url).length, 1);
    await rpc({ type: "control_download", action: { kind: "retry", id: transfer.download_id,
      partition, url: transfer.url, source: 6 } }, "retry in original context");
    const retry = await waitFor(e => e.type === "download_started" && e.retry_of === transfer.download_id, "retry row");
    await waitFor(e => e.type === "download_progress" && e.download_id === retry.download_id &&
      e.state === "completed", "retry complete");
    assert.equal(fs.readFileSync(retry.save_path, "utf8"), "hello world!");
    assert.equal((await readiness()).safe_to_sleep, true);
    await marker(6, "window.upload = fetch('/fixture-upload', {method:'POST', body:'fixture'}).then(r=>r.text()); true");
    for (let i = 0; i < 50 && !seenRequests.includes("/fixture-upload"); i++) {
      await new Promise(resolve => setTimeout(resolve, 5));
    }
    assert.ok(seenRequests.includes("/fixture-upload"));
    assert.equal((await readiness()).safe_to_sleep, false);
    assert.equal(await marker(6, "upload"), "received");
    assert.equal((await readiness()).safe_to_sleep, true);
    await marker(6, "window.testCapture = navigator.mediaDevices.getUserMedia({audio:true}); true");
    const captureRequest = await waitFor(e => e.type === "permission_requested" &&
      e.buffer_id === 6 && e.permission === "media", "microphone permission");
    assert.equal((await readiness()).safe_to_sleep, false, "pending microphone prompt");
    send({ type: "respond_permission", req_id: captureRequest.req_id, allow: true, remember: false });
    await marker(6, "location.hash='call'; true");
    assert.equal((await readiness()).safe_to_sleep, false, "media grant survives fragment navigation");
    const beforeNavigation = events.length;
    await marker(6, "location.assign('/after-call'); true");
    await waitFor(e => events.indexOf(e) >= beforeNavigation && e.type === "load_state_changed" &&
      e.buffer_id === 6 && !e.loading, "new document after microphone grant");
    assert.equal((await readiness()).safe_to_sleep, true, "new document can sleep");
    await marker(6, "const field=document.body.appendChild(document.createElement('input')); field.value='draft'; field.dispatchEvent(new Event('input',{bubbles:true})); true");
    assert.equal((await readiness()).dirty_form, true);
    assert.equal((await readiness()).safe_to_sleep, false);
    // Block this fixture's renderer long enough to miss the preload RPC deadline.
    await marker(6, "setTimeout(() => { const end=performance.now()+4500; while(performance.now()<end) {} }, 0); true");
    await new Promise(resolve => setTimeout(resolve, 50));
    await assert.rejects(readiness, /preload RPC .* timed out/);
    console.log("[5/6] CDP JS confirm(), file chooser upload, and DevTools /json/list verified");

    // Gate 6: SSH SOCKS5 proxy with <-loopback> reaching 127.0.0.1:<httpPort>.
    const sshPartition = "ssh_test_host";
    await rpc(
      {
        type: "set_partition_proxy",
        partition: sshPartition,
        config: {
          mode: "fixed_servers",
          proxy_rules: `socks5://127.0.0.1:${socksPort}`,
          proxy_bypass_rules: "<-loopback>",
        },
      },
      "set_partition_proxy"
    );
    await rpc(
      {
        type: "create_runtime",
        buffer_id: 4,
        runtime_gen: 1,
        partition: sshPartition,
        url: `http://127.0.0.1:${httpPort}/proxied`,
        viewport: { width_px: 640, height_px: 480, dpr: 1.0 },
        user_agent: null,
        gpu_osr: false,
        max_fps: 60,
        blocker_enabled: false,
        no_script_enabled: false,
      },
      "create_runtime ssh proxied"
    );
    await waitFor(
      (e) => e.type === "load_state_changed" && e.buffer_id === 4 && !e.loading,
      "ssh proxied page load"
    );
    assert.ok(
      connectedTargets.includes(`127.0.0.1:${httpPort}`),
      `expected SOCKS5 proxy to receive 127.0.0.1:${httpPort}, got ${JSON.stringify(connectedTargets)}`
    );
    console.log("[6/6] SSH SOCKS5 proxy with <-loopback> verified");

    send({ type: "shutdown" });
    await new Promise((r) => setTimeout(r, 300));
    assert.deepEqual(events.filter(e => e.type === "window_shown"), [], "OSR windows must stay hidden");
    console.log("ALL 6 ELECTRON OSR MILESTONE-0 GATES PASSED");
  } finally {
    worker.kill();
    httpSrv.close();
    socksSrv.close();
    fs.rmSync(fixtureHome, { recursive: true, force: true });
    fs.rmSync(tempUpload, { force: true });
  }
}

main().catch((err) => {
  console.error(err);
  process.exit(1);
});
