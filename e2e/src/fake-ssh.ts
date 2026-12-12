import fs from "node:fs";
import net from "node:net";
import path from "node:path";

const fixtureDir = process.env.SSH_FIXTURE;
if (!fixtureDir) {
  process.exit(1);
}
if (fs.existsSync(path.join(fixtureDir, "fail"))) {
  process.exit(1);
}

const dIdx = process.argv.indexOf("-D");
if (dIdx < 0 || dIdx + 1 >= process.argv.length) {
  process.exit(1);
}
const port = Number.parseInt(process.argv[dIdx + 1].split(":")[1] ?? "", 10);
if (!Number.isInteger(port) || port <= 0) {
  process.exit(1);
}

function writeAtomic(filePath: string, content: string): void {
  const tmpPath = `${filePath}.tmp.${process.pid}.${Date.now()}`;
  fs.writeFileSync(tmpPath, content);
  fs.renameSync(tmpPath, filePath);
}

const server = net.createServer((socket) => {
  socket.on("error", () => {});
  let buf = Buffer.alloc(0);
  let state: "greeting" | "request" | "http" = "greeting";

  socket.on("data", (chunk: Buffer) => {
    buf = Buffer.concat([buf, chunk]);
    while (true) {
      if (state === "greeting") {
        if (buf.length < 2) return;
        const nmethods = buf[1];
        if (buf.length < 2 + nmethods) return;
        buf = buf.subarray(2 + nmethods);
        socket.write(Buffer.from([0x05, 0x00]));
        state = "request";
        continue;
      }

      if (state === "request") {
        if (buf.length < 4) return;
        const atyp = buf[3];
        let host: string;
        let destPort: number;
        let consumed: number;
        if (atyp === 1) {
          if (buf.length < 10) return;
          host = `${buf[4]}.${buf[5]}.${buf[6]}.${buf[7]}`;
          destPort = buf.readUInt16BE(8);
          consumed = 10;
        } else if (atyp === 3) {
          if (buf.length < 5) return;
          const len = buf[4];
          if (buf.length < 7 + len) return;
          host = buf.subarray(5, 5 + len).toString("utf8");
          destPort = buf.readUInt16BE(5 + len);
          consumed = 7 + len;
        } else {
          socket.destroy();
          return;
        }
        buf = buf.subarray(consumed);
        if (host !== "127.0.0.1" || destPort !== 18765) {
          socket.destroy();
          return;
        }
        socket.write(Buffer.from([0x05, 0x00, 0x00, 0x01, 0, 0, 0, 0, 0, 0]));
        state = "http";
        continue;
      }

      const nlIdx = buf.indexOf(0x0a);
      if (nlIdx < 0) return;
      const firstLine = buf.subarray(0, nlIdx + 1).toString("utf8");
      if (firstLine.startsWith("GET /fixture ")) {
        writeAtomic(path.join(fixtureDir, "served"), String(process.pid));
        const body =
          `<!doctype html><html><head><meta charset="utf-8" />` +
          `<title>SshFixture:${process.pid}</title>` +
          `<style>html,body{margin:0;width:100%;height:100%;background:#229966;}</style>` +
          `</head><body>SshFixture:${process.pid}</body></html>`;
        socket.end(
          `HTTP/1.1 200 OK\r\n` +
            `Content-Type: text/html; charset=utf-8\r\n` +
            `Cache-Control: no-store\r\n` +
            `Content-Length: ${Buffer.byteLength(body)}\r\n` +
            `Connection: close\r\n\r\n` +
            body,
        );
      } else {
        socket.end("HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
      }
      return;
    }
  });
});

server.listen(port, "127.0.0.1", () => {
  writeAtomic(path.join(fixtureDir, "pid"), String(process.pid));
});

process.on("SIGTERM", () => process.exit(0));
process.on("SIGINT", () => process.exit(0));
