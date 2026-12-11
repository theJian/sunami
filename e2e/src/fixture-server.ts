export interface FixtureServer {
  baseUrl: string;
  url(path: string): string;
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

export function startFixtureServer(): FixtureServer {
  const server = Bun.serve({
    port: 0,
    hostname: "127.0.0.1",
    fetch(req) {
      const { pathname } = new URL(req.url);
      if (pathname === "/interactive") {
        return new Response(INTERACTIVE_HTML, {
          headers: { "content-type": "text/html; charset=utf-8" },
        });
      }
      if (pathname === "/scroll") {
        return new Response(SCROLL_HTML, {
          headers: { "content-type": "text/html; charset=utf-8" },
        });
      }
      return new Response("Not Found", { status: 404 });
    },
  });

  const baseUrl = `http://127.0.0.1:${server.port}`;
  return {
    baseUrl,
    url(path: string): string {
      const normalized = path.startsWith("/") ? path : `/${path}`;
      return `${baseUrl}${normalized}`;
    },
    close(): void {
      server.stop(true);
    },
  };
}
