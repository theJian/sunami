export interface FixtureServer {
  baseUrl: string;
  url(path: string): string;
  requests(): string[];
  clearRequests(): void;
  close(): void;
}

const INTERACTIVE_HTML = `<!doctype html>
<html>
<head>
  <meta charset="utf-8" />
  <title>interactive</title>
  <style>
    html, body {
      margin: 0;
      padding: 0;
      width: 100%;
      height: 100%;
      background: #e6321e;
      overflow: hidden;
    }
    #btn {
      position: absolute;
      left: 40px;
      top: 40px;
      width: 240px;
      height: 120px;
      background: #1e64e6;
      border: none;
      margin: 0;
      padding: 0;
      cursor: pointer;
    }
  </style>
</head>
<body>
  <button id="btn" type="button"></button>
  <script>
    const btn = document.getElementById("btn");
    btn.addEventListener("click", () => {
      document.body.style.background = "#22aa44";
      document.title = "clicked";
    });
  </script>
</body>
</html>`;

const MOUSE_HTML = `<!doctype html>
<title>MouseReady</title>
<style>
  body { margin: 0; width: 2400px; height: 1800px; font: 24px/60px monospace; }
  #target { width: 250px; height: 80px; background: #cc3333; cursor: pointer; }
  #target:hover { background: #228833; }
</style>
<div id="target"></div>
<div>alpha beta gamma</div>
<script>
  let dragged = false;
  addEventListener("mousedown", () => { dragged = false; });
  addEventListener("mousemove", e => {
    if (e.buttons === 1) {
      dragged = true;
      document.title = "Dragging";
    }
  });
  addEventListener("mouseup", e => {
    if (e.button !== 0) return;
    const selection = String(getSelection()).trim();
    document.title = "Up" + e.detail + ":" + e.buttons + ":" + (dragged ? "drag:" : "") + selection;
  });
  document.getElementById("target").addEventListener("contextmenu", e => {
    e.preventDefault();
    document.title = "SiteMenu";
  });
  addEventListener("scroll", () => { document.title = "Offset:" + scrollX + "," + scrollY; });
</script>`;

const SCROLL_HTML = `<!doctype html>
<html>
<head>
  <meta charset="utf-8" />
  <title>scroll:0</title>
  <style>
    html, body {
      margin: 0;
      padding: 0;
      background: #e6321e;
    }
    .top {
      width: 100%;
      height: 600px;
      background: #e6321e;
    }
    .bottom {
      width: 100%;
      height: 1800px;
      background: #1e96e6;
    }
  </style>
</head>
<body>
  <div class="top"></div>
  <div class="bottom"></div>
  <script>
    window.addEventListener("scroll", () => {
      document.title = "scroll:" + Math.round(window.scrollY);
    }, { passive: true });
  </script>
</body>
</html>`;

const PAGE_A_HTML = `<!doctype html>
<html>
<head>
  <meta charset="utf-8" />
  <title>PageAlpha</title>
  <style>
    html, body { margin: 0; padding: 0; width: 100%; height: 100%; background: #cc3333; overflow: hidden; }
    a { position: absolute; left: 20px; color: #ffffff; font: 14px sans-serif; }
    #to-b { top: 20px; }
    #to-c { top: 50px; }
  </style>
</head>
<body>
  <a id="to-b" href="/page-b">Go Beta</a>
  <a id="to-c" href="/page-c">Go Gamma</a>
  <script>
    if (location.hash === "#watch-theme") {
      matchMedia("(prefers-color-scheme: dark)").addEventListener("change", () => {
        document.title = "Unexpected page theme change";
      });
    }
  </script>
</body>
</html>`;

const PAGE_B_HTML = `<!doctype html>
<html>
<head>
  <meta charset="utf-8" />
  <title>PageBeta</title>
  <style>
    html, body { margin: 0; padding: 0; width: 100%; height: 100%; background: #228833; overflow: hidden; }
    a { position: absolute; left: 20px; top: 20px; color: #ffffff; font: 14px sans-serif; }
  </style>
</head>
<body>
  <a id="to-c" href="/page-c">Go Gamma</a>
</body>
</html>`;

const PAGE_C_HTML = `<!doctype html>
<html>
<head>
  <meta charset="utf-8" />
  <title>PageGamma</title>
  <style>
    html, body { margin: 0; padding: 0; width: 100%; height: 100%; background: #2255cc; overflow: hidden; }
  </style>
</head>
<body></body>
</html>`;

const PAGE_PREFIX_HTML = `<!doctype html>
<html>
<head>
  <meta charset="utf-8" />
  <title>PagePrefix</title>
  <style>html, body { margin: 0; padding: 0; width: 100%; height: 100%; background: #aa8822; overflow: hidden; }</style>
</head>
<body></body>
</html>`;

const PAGE_PREFIX_SUB_HTML = `<!doctype html>
<html>
<head>
  <meta charset="utf-8" />
  <title>PagePrefixSub</title>
  <style>html, body { margin: 0; padding: 0; width: 100%; height: 100%; background: #8822aa; overflow: hidden; }</style>
</head>
<body></body>
</html>`;

const LONG_PAGE_HTML = `<!doctype html>
<html>
<head>
  <meta charset="utf-8" />
  <title>pos:0,0</title>
  <style>
    html, body { margin: 0; padding: 0; width: 2000px; }
    .band { position: relative; width: 2000px; padding-left: 20px; box-sizing: border-box; color: #ffffff; font: 16px sans-serif; }
    .top { height: 600px; background: #e6321e; }
    .mid { height: 1000px; background: #22aa44; }
    .bot { height: 1400px; background: #1e64e6; }
    h1, h2, p { margin: 0; padding-top: 16px; width: 220px; }
  </style>
</head>
<body>
  <div class="band top"><h1>Top Section</h1><p>alpha needle</p></div>
  <div class="band mid"><h2>Middle Target</h2><p>beta needle</p></div>
  <div class="band bot"><h2>Bottom Anchor</h2><p>gamma needle</p></div>
  <script>
    window.addEventListener("scroll", () => {
      document.title = "pos:" + Math.round(window.scrollX) + "," + Math.round(window.scrollY);
    }, { passive: true });
  </script>
</body>
</html>`;

const FORMS_HTML = `<!doctype html>
<html>
<head>
  <meta charset="utf-8" />
  <title>Forms</title>
  <style>
    html, body { margin: 0; padding: 0; width: 100%; height: 100%; background: #f2f2f2; font: 14px sans-serif; }
    #txt { position: absolute; left: 40px; top: 30px; width: 240px; height: 32px; }
    #btn-one { position: absolute; left: 40px; top: 80px; width: 160px; height: 32px; }
    #lnk-beta { position: absolute; left: 40px; top: 130px; }
    #lnk-gamma { position: absolute; left: 40px; top: 170px; }
    #file-up { position: absolute; left: 40px; top: 210px; }
    #btn-confirm { position: absolute; left: 40px; top: 250px; width: 160px; height: 28px; }
    #btn-prompt { position: absolute; left: 40px; top: 290px; width: 160px; height: 28px; }
  </style>
</head>
<body>
  <input id="txt" type="text" />
  <button id="btn-one" type="button">First Action</button>
  <a id="lnk-beta" href="/page-b">Open Beta Link</a>
  <a id="lnk-gamma" href="/page-c">Open Gamma Link</a>
  <input id="file-up" type="file" />
  <button id="btn-confirm" type="button">Ask Confirm</button>
  <button id="btn-prompt" type="button">Ask Prompt</button>
  <script>
    const txt = document.getElementById("txt");
    txt.addEventListener("input", () => {
      document.title = "val:" + txt.value;
    });
    document.getElementById("btn-one").addEventListener("click", () => {
      document.body.style.background = "#22aa44";
      document.title = "btn:one";
    });
    const fileUp = document.getElementById("file-up");
    fileUp.addEventListener("change", () => {
      document.title = "file:" + (fileUp.files[0] ? fileUp.files[0].name : "");
    });
    document.getElementById("btn-confirm").addEventListener("click", () => {
      setTimeout(() => {
        const ok = confirm("Proceed?");
        document.title = "confirm:" + ok;
      }, 0);
    });
    document.getElementById("btn-prompt").addEventListener("click", () => {
      setTimeout(() => {
        const ans = prompt("Name?", "Sunami");
        document.title = "prompt:" + ans;
      }, 0);
    });
    window.addEventListener("keydown", (ev) => {
      if (ev.key === "Escape") {
        document.title = "esc-seen";
      }
    });
  </script>
</body>
</html>`;

const MODES_HTML = `<!doctype html>
<html>
<head>
  <meta charset="utf-8" />
  <title>ModesFixture</title>
  <style>
    html, body { margin: 0; padding: 0; width: 100%; height: 100%; background: #ffffff; color: #111111; font: 16px sans-serif; }
    article { width: 300px; margin: 20px; }
    nav { margin: 20px; }
  </style>
</head>
<body>
  <article>
    <h1>Reader Headline</h1>
    <p>Clean article paragraph for reader mode extraction.</p>
  </article>
  <nav>Sidebar noise</nav>
  <script>
    window.__inlineRan = true;
    if (!document.title.startsWith("script:ad")) {
      document.title = "script:inline";
    }
  </script>
  <script src="/ad-banner.js"></script>
</body>
</html>`;

const STORAGE_HTML = `<!doctype html>
<html>
<head>
  <meta charset="utf-8" />
  <title>Storage</title>
  <style>
    html, body { margin: 0; padding: 0; width: 100%; height: 100%; background: #226688; color: #ffffff; font: 14px sans-serif; }
    #open-pop { position: absolute; left: 20px; top: 20px; width: 160px; height: 32px; }
  </style>
</head>
<body>
  <button id="open-pop" type="button">Open Popup</button>
  <script>
    const q = new URLSearchParams(location.search);
    if (q.get("set")) {
      localStorage.setItem("tag", q.get("set"));
    }
    document.cookie = "sid=parent123; path=/";
    document.title = "tag:" + (localStorage.getItem("tag") || "none");
    window.addEventListener("message", (ev) => {
      document.title = "popup-ok:" + ev.data;
    });
    document.getElementById("open-pop").addEventListener("click", () => {
      window.open("/popup-child", "_blank", "width=400,height=300");
    });
  </script>
</body>
</html>`;

const POPUP_CHILD_HTML = `<!doctype html>
<html>
<head>
  <meta charset="utf-8" />
  <title>PopupChild</title>
  <style>html, body { margin: 0; background: #cc8822; }</style>
</head>
<body>
  <script>
    if (window.opener) {
      window.opener.postMessage(document.cookie, "*");
    }
    setTimeout(() => window.close(), 150);
  </script>
</body>
</html>`;

const DOWNLOAD_PAGE_HTML = `<!doctype html>
<html>
<head>
  <meta charset="utf-8" />
  <title>Downloads</title>
  <style>
    html, body { margin: 0; padding: 0; width: 100%; height: 100%; background: #334455; font: 14px sans-serif; }
    a { position: absolute; left: 20px; color: #ffffff; }
    #dl-slow { top: 20px; }
    #dl-fast { top: 60px; }
  </style>
</head>
<body>
  <a id="dl-slow" href="/download-slow">Slow Download</a>
  <a id="dl-fast" href="/download-fast">Fast Download</a>
</body>
</html>`;

const AUDIO_HTML5_PAGE = `<!doctype html>
<html>
<head>
  <meta charset="utf-8" />
  <title>audio:idle</title>
  <style>
    html, body { margin: 0; padding: 0; width: 100%; height: 100%; background: #e6321e; }
    button { position: absolute; left: 20px; width: 160px; height: 32px; }
    #play { top: 20px; }
    #pause { top: 70px; }
  </style>
</head>
<body>
  <audio id="aud" src="/audio.wav" loop></audio>
  <button id="play" type="button">Play Sound</button>
  <button id="pause" type="button">Pause Sound</button>
  <script>
    const aud = document.getElementById("aud");
    const updatePlaying = () => {
      if (!aud.paused) {
        document.title = "audio:playing:" + Math.floor(aud.currentTime * 10);
      }
    };
    aud.addEventListener("timeupdate", updatePlaying);
    setInterval(updatePlaying, 120);
    document.getElementById("play").addEventListener("click", () => {
      aud.play().then(() => {
        document.body.style.background = "#22aa44";
        updatePlaying();
      }).catch((err) => {
        document.title = "audio:error:" + (err && err.name ? err.name : String(err));
      });
    });
    document.getElementById("pause").addEventListener("click", () => {
      aud.pause();
      document.body.style.background = "#e6321e";
      document.title = "audio:paused:" + Math.floor(aud.currentTime * 10);
    });
  </script>
</body>
</html>`;

const AUDIO_WEBAUDIO_PAGE = `<!doctype html>
<html>
<head>
  <meta charset="utf-8" />
  <title>webaudio:idle</title>
  <style>
    html, body { margin: 0; padding: 0; width: 100%; height: 100%; background: #e6321e; }
    button { position: absolute; left: 20px; width: 160px; height: 32px; }
    #start { top: 20px; }
    #stop { top: 70px; }
  </style>
</head>
<body>
  <button id="start" type="button">Start Tone</button>
  <button id="stop" type="button">Stop Tone</button>
  <script>
    let ctx = null;
    let osc = null;
    let analyser = null;
    let timer = null;
    document.getElementById("start").addEventListener("click", async () => {
      if (!ctx) {
        ctx = new AudioContext();
        osc = ctx.createOscillator();
        osc.frequency.value = 440;
        const gain = ctx.createGain();
        gain.gain.value = 0.025;
        analyser = ctx.createAnalyser();
        analyser.fftSize = 256;
        osc.connect(gain);
        gain.connect(analyser);
        analyser.connect(ctx.destination);
        osc.start();
      }
      await ctx.resume();
      document.body.style.background = "#22aa44";
      const buf = new Float32Array(analyser.fftSize);
      const check = () => {
        if (!analyser || !ctx || ctx.state !== "running") return;
        analyser.getFloatTimeDomainData(buf);
        let sum = 0;
        for (let i = 0; i < buf.length; i++) sum += buf[i] * buf[i];
        const rms = Math.sqrt(sum / buf.length);
        document.title = "webaudio:running:" + (rms > 0.001);
      };
      if (timer) clearInterval(timer);
      timer = setInterval(check, 80);
      check();
    });
    document.getElementById("stop").addEventListener("click", async () => {
      if (timer) { clearInterval(timer); timer = null; }
      if (ctx) { await ctx.suspend(); }
      document.body.style.background = "#e6321e";
      document.title = "webaudio:stopped";
    });
  </script>
</body>
</html>`;

const ANIM_HTML = `<!doctype html>
<html>
<head>
  <meta charset="utf-8" />
  <title>anim:0</title>
  <style>
    html, body { margin: 0; padding: 0; width: 100%; height: 100%; background: rgb(16, 32, 48); overflow: hidden; }
  </style>
</head>
<body>
  <script>
    let frame = 0;
    function tick() {
      frame += 1;
      const r = (frame * 17) % 256;
      const g = (frame * 31) % 256;
      const b = (frame * 53) % 256;
      document.body.style.background = "rgb(" + r + "," + g + "," + b + ")";
      document.title = "anim:" + frame;
      requestAnimationFrame(tick);
    }
    requestAnimationFrame(tick);
  </script>
</body>
</html>`;

const PARTIAL_REFLOW_HTML = `<!doctype html>
<html>
<head>
  <meta charset="utf-8" />
  <title>geom:0:0</title>
  <style>
    html, body { margin: 0; padding: 0; width: 100%; height: 100%; background: #e6321e; overflow: hidden; }
    #patch-btn {
      position: absolute;
      left: 40px;
      top: 40px;
      width: 80px;
      height: 80px;
      background: #1e64e6;
      border: none;
      margin: 0;
      padding: 0;
    }
  </style>
</head>
<body>
  <button id="patch-btn" type="button"></button>
  <script>
    let resizes = 0;
    const update = () => {
      document.title = "geom:" + window.innerHeight + ":" + resizes;
    };
    window.addEventListener("resize", () => {
      resizes += 1;
      update();
    });
    update();
    const btn = document.getElementById("patch-btn");
    btn.addEventListener("click", () => {
      btn.style.background = "#22aa44";
    });
  </script>
</body>
</html>`;

const DPR_TARGET_HTML = `<!doctype html>
<html>
<head>
  <meta charset="utf-8" />
  <title>dpr:ready</title>
  <style>
    html, body { margin: 0; padding: 0; width: 100%; height: 100%; background: #e6321e; overflow: hidden; }
    #dpr-btn {
      position: absolute;
      left: 400px;
      top: 200px;
      width: 80px;
      height: 60px;
      background: #1e64e6;
      border: none;
      margin: 0;
      padding: 0;
    }
  </style>
</head>
<body>
  <button id="dpr-btn" type="button"></button>
  <script>
    const btn = document.getElementById("dpr-btn");
    btn.addEventListener("click", (ev) => {
      ev.stopPropagation();
      document.body.style.background = "#22aa44";
      document.title = "dpr:hit";
    });
    document.body.addEventListener("click", (ev) => {
      document.title = "dpr:miss:" + Math.round(ev.clientX) + "," + Math.round(ev.clientY);
    });
  </script>
</body>
</html>`;

const PERM_GEO_HTML = `<!doctype html>
<html>
<head>
  <meta charset="utf-8" />
  <title>geo:pending</title>
  <style>
    html, body { margin: 0; padding: 0; width: 100%; height: 100%; background: #225588; color: #ffffff; font: 14px sans-serif; }
    #req-geo { position: absolute; left: 20px; top: 20px; width: 160px; height: 32px; }
  </style>
</head>
<body>
  <button id="req-geo" type="button">Request Geo</button>
  <script>
    function triggerGeo() {
      document.title = "geo:requesting";
      const report = (msg) => {
        document.title = msg;
        if (window.parent !== window) {
          window.parent.postMessage(msg, "*");
        }
      };
      if (!navigator.geolocation) {
        report("geo:unsupported");
        return;
      }
      navigator.geolocation.getCurrentPosition(
        () => report("geo:ok"),
        (err) => report("geo:err:" + err.code),
        { timeout: 600, maximumAge: 0 }
      );
    }
    document.getElementById("req-geo").addEventListener("click", triggerGeo);
    if (new URLSearchParams(location.search).get("auto") === "1") {
      triggerGeo();
    }
  </script>
</body>
</html>`;

const PERM_IFRAME_HTML = `<!doctype html>
<html>
<head>
  <meta charset="utf-8" />
  <title>iframe:pending</title>
  <style>
    html, body { margin: 0; padding: 0; width: 100%; height: 100%; background: #336644; }
    iframe { width: 320px; height: 160px; border: 0; }
  </style>
</head>
<body>
  <iframe id="child" allow="geolocation"></iframe>
  <script>
    window.addEventListener("message", (ev) => {
      document.title = "iframe:" + ev.data;
    });
    const src = new URLSearchParams(location.search).get("src");
    if (src) {
      document.getElementById("child").src = src;
    }
  </script>
</body>
</html>`;

const DIALOGS_EDGE_HTML = `<!doctype html>
<html>
<head>
  <meta charset="utf-8" />
  <title>DialogsEdge</title>
  <style>
    html, body { margin: 0; padding: 0; width: 100%; height: 100%; background: #eeeeee; font: 14px sans-serif; }
    #btn-alert { position: absolute; left: 20px; top: 20px; width: 160px; height: 28px; }
    #btn-confirm { position: absolute; left: 20px; top: 60px; width: 160px; height: 28px; }
    #btn-prompt { position: absolute; left: 20px; top: 100px; width: 160px; height: 28px; }
    #btn-overlap { position: absolute; left: 20px; top: 140px; width: 160px; height: 28px; }
    #file-multi { position: absolute; left: 20px; top: 185px; }
    #btn-check-files { position: absolute; left: 20px; top: 220px; width: 160px; height: 28px; }
  </style>
</head>
<body>
  <button id="btn-alert" type="button">Trigger Alert</button>
  <button id="btn-confirm" type="button">Trigger Confirm</button>
  <button id="btn-prompt" type="button">Trigger Prompt</button>
  <button id="btn-overlap" type="button">Trigger Overlap</button>
  <input id="file-multi" type="file" multiple aria-label="Upload Multi" />
  <button id="btn-check-files" type="button">Check Files</button>
  <script>
    document.getElementById("btn-alert").addEventListener("click", () => {
      setTimeout(() => {
        alert("Hello Alert");
        document.title = "alert:done";
      }, 0);
    });
    document.getElementById("btn-confirm").addEventListener("click", () => {
      setTimeout(() => {
        const ok = confirm("Confirm Action?");
        document.title = "confirm:" + ok;
      }, 0);
    });
    document.getElementById("btn-prompt").addEventListener("click", () => {
      setTimeout(() => {
        const val = prompt("Enter Value?", "Init");
        document.title = "prompt:" + String(val);
      }, 0);
    });
    document.getElementById("btn-overlap").addEventListener("click", () => {
      navigator.geolocation.getCurrentPosition(
        () => {},
        () => {},
        { timeout: 600, maximumAge: 0 }
      );
      setTimeout(() => {
        alert("Queued Second");
        document.title = "overlap:done";
      }, 150);
    });
    const fileMulti = document.getElementById("file-multi");
    fileMulti.addEventListener("change", () => {
      const names = Array.from(fileMulti.files || []).map((f) => f.name).sort().join(",");
      document.title = "files:" + names + ":" + (fileMulti.files ? fileMulti.files.length : 0);
    });
    document.getElementById("btn-check-files").addEventListener("click", () => {
      document.title = "filecount:" + (fileMulti.files ? fileMulti.files.length : 0);
    });
  </script>
</body>
</html>`;

const SECURITY_CHECK_HTML = `<!doctype html>
<html>
<head>
  <meta charset="utf-8" />
  <title>SecurityPending</title>
  <style>html, body { margin: 0; padding: 0; width: 100%; height: 100%; background: #cc3333; }</style>
</head>
<body>
  <script>
    const ua = navigator.userAgent || "";
    const hasChrome = ua.includes("Chrome/");
    const defaultUa = hasChrome && /Electron\\//i.test(ua);
    const sandboxed =
      typeof require === "undefined" &&
      typeof process === "undefined" &&
      !("ipcRenderer" in window) &&
      !("electron" in window);
    document.title = "sec:ua=" + defaultUa + ":sb=" + sandboxed;
    if (defaultUa && sandboxed) {
      document.body.style.background = "#22aa44";
    }
  </script>
</body>
</html>`;

const POPUP_BG_TEST_HTML = `<!doctype html>
<html>
<head>
  <meta charset="utf-8" />
  <title>PopupBgTest</title>
  <style>
    html, body { margin: 0; padding: 0; width: 100%; height: 100%; background: #224466; color: #ffffff; font: 14px sans-serif; }
    #blank-link { position: absolute; left: 20px; top: 20px; width: 160px; height: 30px; line-height: 30px; text-align: center; display: block; background: #aa5522; color: #ffffff; text-decoration: none; }
    #feat-pop { position: absolute; left: 20px; top: 70px; width: 160px; height: 32px; }
  </style>
</head>
<body>
  <a id="blank-link" href="/page-b" target="_blank">Blank Link</a>
  <button id="feat-pop" type="button">Featured Popup</button>
  <script>
    document.cookie = "sid=bgparent; path=/";
    window.addEventListener("message", (ev) => {
      document.title = "feat-ok:" + ev.data;
    });
    document.getElementById("feat-pop").addEventListener("click", () => {
      window.open("/popup-child", "_blank", "width=400,height=300");
    });
  </script>
</body>
</html>`;

const PRIVATE_PARENT_HTML = `<!doctype html>
<html>
<head>
  <meta charset="utf-8" />
  <title>PrivateParent</title>
  <style>
    html, body { margin: 0; padding: 0; width: 100%; height: 100%; background: #335577; color: #ffffff; font: 14px sans-serif; }
    #open-priv-pop { position: absolute; left: 20px; top: 20px; width: 180px; height: 32px; }
  </style>
</head>
<body>
  <button id="open-priv-pop" type="button">Open Private Popup</button>
  <a id="open-priv-tab" href="/private-child" style="position:absolute;left:20px;top:70px;color:#ffffff">Open Private Tab</a>
  <script>
    const q = new URLSearchParams(location.search);
    const val = q.get("set");
    if (val) {
      localStorage.setItem("privtag", val);
      document.cookie = "pc=" + val + "; path=/";
    }
    document.title = "priv:" + (localStorage.getItem("privtag") || "none");
    document.getElementById("open-priv-pop").addEventListener("click", () => {
      window.open("/private-child", "_blank", "width=400,height=300");
    });
  </script>
</body>
</html>`;

const PRIVATE_CHILD_HTML = `<!doctype html>
<html>
<head>
  <meta charset="utf-8" />
  <title>PrivateChild</title>
  <style>html, body { margin: 0; padding: 0; width: 100%; height: 100%; background: #884422; }</style>
</head>
<body>
  <script>
    const tag = localStorage.getItem("privtag") || "none";
    const ck = document.cookie.includes("pc=secret42") ? "ck1" : "ck0";
    document.title = "pchild:" + tag + ":" + ck;
  </script>
</body>
</html>`;

const DOWNLOAD_SLEEPER_PAGE_HTML = `<!doctype html>
<html>
<head>
  <meta charset="utf-8" />
  <title>SleeperDlPage</title>
  <style>
    html, body { margin: 0; padding: 0; width: 100%; height: 100%; background: #223355; font: 14px sans-serif; }
    a { position: absolute; left: 20px; top: 20px; color: #ffffff; }
  </style>
</head>
<body>
  <a id="dl-sleeper" href="/download-sleeper">Start Sleeper Download</a>
</body>
</html>`;

const US_TARGET_HTML = `<!doctype html>
<html>
<head>
  <meta charset="utf-8" />
  <title>UsTarget</title>
  <script>window.beforeInline = window.__us?.join(",");</script>
  <style>html, body { margin: 0; padding: 0; width: 100%; height: 100%; background: #ffffff; }</style>
</head>
<body><p>UserScript Target</p>
  <iframe src="/us-frame" hidden></iframe>
  <script>
    window.addEventListener("load", () => {
      location.hash = "top";
      frames[0].location.hash = "child";
      setTimeout(() => {
        document.title = "checked:" + window.beforeInline + ":" + window.__us?.join(",");
      }, 150);
    });
  </script>
</body>
</html>`;

const US_OTHER_HTML = `<!doctype html>
<html>
<head>
  <meta charset="utf-8" />
  <title>UsOther</title>
  <style>html, body { margin: 0; padding: 0; width: 100%; height: 100%; background: #ffffff; }</style>
</head>
<body><p>UserScript Other</p></body>
</html>`;

const HOMEPAGE_HTML = `<!doctype html>
<html>
<head>
  <meta charset="utf-8" />
  <title>CustomHome</title>
  <style>html, body { margin: 0; padding: 0; width: 100%; height: 100%; background: #226688; }</style>
</head>
<body></body>
</html>`;

const AUTO_REGEX_HTML = `<!doctype html>
<html>
<head>
  <meta charset="utf-8" />
  <title>AutoRegexPage</title>
  <style>html, body { margin: 0; padding: 0; width: 100%; height: 100%; background: #ffffff; }</style>
</head>
<body>
  <script src="/ad-banner.js"></script>
</body>
</html>`;

function escapeHtml(raw: string): string {
  return raw
    .replaceAll("&", "&amp;")
    .replaceAll("<", "&lt;")
    .replaceAll(">", "&gt;")
    .replaceAll('"', "&quot;");
}

const SHADOW_HINTS_HTML = `<!doctype html>
<html>
<head>
  <meta charset="utf-8" />
  <title>ShadowHints</title>
  <style>
    html, body { margin: 0; padding: 0; width: 100%; height: 100%; background: #f0f0f0; font: 14px sans-serif; }
    #plain-link {
      position: absolute; left: 20px; top: 20px;
      display: inline-block; padding: 4px 8px;
      background: #335577; color: #ffffff; text-decoration: none;
    }
  </style>
</head>
<body>
  <a id="plain-link" href="/page-a">Plain Alpha</a>
  <div id="shadow-host"></div>
  <script>
    const host = document.getElementById("shadow-host");
    const root = host.attachShadow({ mode: "open" });

    const link = document.createElement("a");
    link.id = "shadow-link";
    link.href = "/page-b";
    link.textContent = "Shadow Link Beta";
    link.style.cssText = "position:fixed;left:20px;top:80px;display:inline-block;padding:4px 8px;background:#224488;color:#ffffff;text-decoration:none;";
    root.appendChild(link);

    const input = document.createElement("input");
    input.id = "shadow-input";
    input.type = "text";
    input.setAttribute("aria-label", "Shadow Field");
    input.style.cssText = "position:fixed;left:20px;top:140px;width:200px;height:28px;";
    input.addEventListener("input", () => {
      document.title = "shadow-val:" + input.value;
    });
    root.appendChild(input);
  </script>
</body>
</html>`;

const INPUT_EDGE_HTML = `<!doctype html>
<html>
<head>
  <meta charset="utf-8" />
  <title>InputEdge</title>
  <style>
    html, body { margin: 0; padding: 0; width: 100%; height: 100%; background: #f2f2f2; font: 14px sans-serif; }
    #edge-input { position: absolute; left: 20px; top: 20px; width: 260px; height: 36px; }
  </style>
</head>
<body>
  <input id="edge-input" type="text" value="hello world" />
  <script>
    window.__metaKeys = [];
    const el = document.getElementById("edge-input");
    const renderMeta = () => {
      const active = (document.activeElement && document.activeElement.id) || "none";
      return "meta:" + window.__metaKeys.join(",") + ":active=" + active;
    };
    el.addEventListener("focus", () => {
      document.title = "focus:in";
    });
    el.addEventListener("blur", () => {
      document.title = "focus:out";
    });
    el.addEventListener("input", () => {
      document.title = (window.__metaKeys.length > 0 ? renderMeta() + "|val:" : "val:") + el.value;
    });
    el.addEventListener("keydown", (e) => {
      if (e.metaKey && !e.ctrlKey && !e.altKey && e.key.length === 1) {
        window.__metaKeys.push(e.key.toLowerCase());
        document.title = renderMeta();
      }
    });
  </script>
</body>
</html>`;

function buildToneWav(durationSecs = 8, sampleRate = 22050, freq = 440, amp = 0.025): ArrayBuffer {
  const numSamples = durationSecs * sampleRate;
  const dataBytes = numSamples * 2;
  const buf = new ArrayBuffer(44 + dataBytes);
  const view = new DataView(buf);
  const writeStr = (off: number, s: string) => {
    for (let i = 0; i < s.length; i++) view.setUint8(off + i, s.charCodeAt(i));
  };
  writeStr(0, "RIFF");
  view.setUint32(4, 36 + dataBytes, true);
  writeStr(8, "WAVE");
  writeStr(12, "fmt ");
  view.setUint32(16, 16, true); // PCM
  view.setUint16(20, 1, true); // PCM format
  view.setUint16(22, 1, true); // mono
  view.setUint32(24, sampleRate, true);
  view.setUint32(28, sampleRate * 2, true);
  view.setUint16(32, 2, true);
  view.setUint16(34, 16, true);
  writeStr(36, "data");
  view.setUint32(40, dataBytes, true);
  const maxAmp = Math.round(amp * 32767);
  for (let i = 0; i < numSamples; i++) {
    const sample = Math.round(Math.sin((2 * Math.PI * freq * i) / sampleRate) * maxAmp);
    view.setInt16(44 + i * 2, sample, true);
  }
  return buf;
}

const TONE_WAV = buildToneWav();

export function startFixtureServer(): FixtureServer {
  const seenRequests: string[] = [];
  let slowHits = 0;
  let nocacheHits = 0;

  const html = (body: string) =>
    new Response(body, { headers: { "content-type": "text/html; charset=utf-8" } });

  const server = Bun.serve({
    port: 0,
    hostname: "127.0.0.1",
    fetch(req) {
      const parsedUrl = new URL(req.url);
      const { pathname } = parsedUrl;
      seenRequests.push(pathname);
      switch (pathname) {
        case "/mouse-select-frame":
          return html(`<!doctype html><title>MouseSelectFrame</title>
            <iframe style="position:absolute;left:100px;top:60px;border:none" width="350" height="240"
              src="http://localhost:${parsedUrl.port}/mouse-select"></iframe>`);
        case "/mouse-select":
          return html(`<!doctype html><title>MouseSelect</title>
            <style>
              body { background: #cc3333 }
              select { width: 160px; height: 40px }
              option { height: 40px }
              option[value=dog] { background: #3366cc }
            </style>
            <select onchange="if (this.value === 'dog') document.body.style.background = '#22aa44'">
              <option>Choose a pet</option><option value="dog">Dog</option>
            </select>`);
        case "/mouse-frame":
          return html(`<!doctype html><title>MouseFrame</title>
            <button style="width:120px;height:60px" onclick="document.title='ParentClicked'">Parent</button>
            <iframe style="position:absolute;left:180px;top:80px;border:4px solid" width="300" height="80"
              src="http://localhost:${parsedUrl.port}/frame-checkbox"></iframe>`);
        case "/frame-checkbox":
          return html(`<!doctype html><style>
            body { background: #cc3333 }
            input { margin: 16px; width: 28px; height: 28px }
            body:has(:checked) { background: #22aa44 }
          </style><input type="checkbox">`);
        case "/interactive":
          return html(INTERACTIVE_HTML);
        case "/mouse":
          return html(MOUSE_HTML);
        case "/scroll-link":
          return html(`<!doctype html><title>ScrollLink</title>
            <a style="display:block;height:80px" target="_blank" rel="noopener noreferrer"
               href="http://localhost:${parsedUrl.port}/scroll">Scroll</a>`);
        case "/scroll":
          return html(SCROLL_HTML);
        case "/page-a":
          return html(PAGE_A_HTML);
        case "/page-b":
          return html(PAGE_B_HTML);
        case "/page-c":
          return html(PAGE_C_HTML);
        case "/page-prefix":
          return html(PAGE_PREFIX_HTML);
        case "/page-prefix/sub":
          return html(PAGE_PREFIX_SUB_HTML);
        case "/long-page":
          return html(LONG_PAGE_HTML);
        case "/smooth-scroll":
          return html(LONG_PAGE_HTML.replace("<html>", '<html style="scroll-behavior: smooth">'));
        case "/loading-page":
          return html(LONG_PAGE_HTML.replace("</body>", '<img src="/pending-image"></body>'));
        case "/pending-image":
          // Keep the load event pending until the browser closes the page.
          return new Response(new ReadableStream(), { headers: { "content-type": "image/png" } });
        case "/forms":
          return html(FORMS_HTML);
        case "/modes":
          return html(MODES_HTML);
        case "/ad-banner.js":
          return new Response(`window.__adLoaded = true; document.title = "script:ad-loaded";`, {
            headers: { "content-type": "application/javascript; charset=utf-8" },
          });
        case "/storage":
          return html(STORAGE_HTML);
        case "/popup-child":
          return html(POPUP_CHILD_HTML);
        case "/download-page":
          return html(DOWNLOAD_PAGE_HTML);
        case "/download-slow": {
          const isFirst = slowHits++ === 0;
          const stream = new ReadableStream({
            async start(controller) {
              controller.enqueue(new TextEncoder().encode("hello " + "x".repeat(4090)));
              if (isFirst) {
                await Bun.sleep(3000);
              } else {
                await Bun.sleep(50);
              }
              if (!req.signal.aborted) {
                controller.enqueue(new TextEncoder().encode("world!"));
                controller.close();
              }
            },
          });
          return new Response(stream, {
            headers: {
              "content-type": "application/octet-stream",
              "x-content-type-options": "nosniff",
              "content-length": "4102",
              "content-disposition": 'attachment; filename="test-dl.txt"',
            },
          });
        }
        case "/download-fast":
          return new Response("hello world!", {
            headers: {
              "content-type": "application/octet-stream",
              "content-length": "12",
              "content-disposition": 'attachment; filename="test-dl.txt"',
            },
          });
        case "/download-sleeper-page":
          return html(DOWNLOAD_SLEEPER_PAGE_HTML);
        case "/download-sleeper": {
          const stream = new ReadableStream({
            async start(controller) {
              controller.enqueue(new TextEncoder().encode("sleeper " + "y".repeat(4090)));
              await Bun.sleep(6000);
              if (!req.signal.aborted) {
                controller.enqueue(new TextEncoder().encode("done!"));
                controller.close();
              }
            },
          });
          return new Response(stream, {
            headers: {
              "content-type": "application/octet-stream",
              "x-content-type-options": "nosniff",
              "content-length": "4103",
              "content-disposition": 'attachment; filename="sleeper-dl.txt"',
            },
          });
        }
        case "/audio.wav":
          return new Response(TONE_WAV, {
            headers: {
              "content-type": "audio/wav",
              "content-length": String(TONE_WAV.byteLength),
            },
          });
        case "/audio-html5":
          return html(AUDIO_HTML5_PAGE);
        case "/audio-webaudio":
          return html(AUDIO_WEBAUDIO_PAGE);
        case "/anim":
          return html(ANIM_HTML);
        case "/partial-reflow":
          return html(PARTIAL_REFLOW_HTML);
        case "/dpr-target":
          return html(DPR_TARGET_HTML);
        case "/perm-geo":
          return html(PERM_GEO_HTML);
        case "/perm-iframe":
          return html(PERM_IFRAME_HTML);
        case "/dialogs-edge":
          return html(DIALOGS_EDGE_HTML);
        case "/security-check":
          return html(SECURITY_CHECK_HTML);
        case "/ua-check": {
          const headerUa = req.headers.get("user-agent") ?? "";
          return html(
            `<!doctype html><html><head><meta charset="utf-8" /><title>UAPending</title></head><body><script>
              const hdr = ${JSON.stringify(headerUa)};
              const js = navigator.userAgent || "";
              const same = hdr === js;
              const isDefault = same && js.includes("Chrome/") && /Electron\\//i.test(js);
              document.title = isDefault ? "ua:default=true" : "ua:same=" + same + ":" + js;
            </script></body></html>`,
          );
        }
        case "/popup-bg-test":
          return html(POPUP_BG_TEST_HTML);
        case "/private-parent":
          return html(PRIVATE_PARENT_HTML);
        case "/private-child":
          return html(PRIVATE_CHILD_HTML);
        case "/us-target":
          return html(US_TARGET_HTML);
        case "/us-frame":
          return html("<!doctype html><title>frame</title>");
        case "/policy-hop":
          return html('<script>location.replace("/policy-redirect")</script>');
        case "/policy-redirect":
          return Response.redirect(new URL("/policy-blocked", req.url));
        case "/policy-blocked":
          return html('<title>BlockedFirst</title><script>document.title="RanInline"</script><script src="/forbidden.js"></script>');
        case "/us-other":
          return html(US_OTHER_HTML);
        case "/homepage":
          return html(HOMEPAGE_HTML);
        case "/auto-regex/123":
          return html(AUTO_REGEX_HTML);
        case "/shadow-hints":
          return html(SHADOW_HINTS_HTML);
        case "/input-edge":
          return html(INPUT_EDGE_HTML);
        case "/nocache": {
          const pragma = req.headers.get("pragma") ?? "";
          const cc = req.headers.get("cache-control") ?? "";
          const bypass = pragma.includes("no-cache") || cc.includes("no-cache");
          const hit = ++nocacheHits;
          return new Response(
            `<!doctype html><html><head><meta charset="utf-8" /><title>nocache:${hit}:bypass=${bypass}</title></head><body>nocache:${hit}</body></html>`,
            {
              headers: {
                "content-type": "text/html; charset=utf-8",
                "cache-control": "public, max-age=3600",
              },
            },
          );
        }
        case "/search": {
          const engine = escapeHtml(parsedUrl.searchParams.get("engine") ?? "");
          const q = escapeHtml(parsedUrl.searchParams.get("q") ?? "");
          return html(`<!doctype html><html><head><meta charset="utf-8" /><title>search:${engine}:${q}</title></head><body>search:${engine}:${q}</body></html>`);
        }
        default:
          return new Response("Not Found", { status: 404 });
      }
    },
  });

  const baseUrl = `http://127.0.0.1:${server.port}`;
  return {
    baseUrl,
    url(path: string): string {
      const normalized = path.startsWith("/") ? path : `/${path}`;
      return `${baseUrl}${normalized}`;
    },
    requests(): string[] {
      return [...seenRequests];
    },
    clearRequests(): void {
      seenRequests.length = 0;
    },
    close(): void {
      server.stop(true);
    },
  };
}
