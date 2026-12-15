import fs from "node:fs";

const mode = fs.readFileSync("mode", "utf8").trim();
fs.appendFileSync("starts", `${mode}\n`);

if (mode === "slow") {
  await Bun.sleep(1000);
}

fs.writeSync(
  1,
  `${JSON.stringify({
    type: "engine_ready",
    pid: process.pid,
    debug_port: 1,
    gpu_osr: mode === "controlled",
    display_scale: 1,
  })}\n`,
);

if (mode === "crash") {
  process.exit(0);
}

process.on("SIGTERM", () => process.exit(0));

let buf = "";
process.stdin.setEncoding("utf8");
process.stdin.on("data", (chunk: string) => {
  buf += chunk;
  let nlIdx: number;
  while ((nlIdx = buf.indexOf("\n")) >= 0) {
    const line = buf.slice(0, nlIdx).trim();
    buf = buf.slice(nlIdx + 1);
    if (!line) continue;
    const req = JSON.parse(line) as { type?: string; req_id?: number; url?: string; gpu_osr?: boolean };
    if (req.type === "shutdown") {
      process.exit(0);
    }
    if (mode !== "controlled") continue;
    if (req.type === "clear_hints") fs.writeFileSync("cleared", "");
    if (req.req_id === undefined) continue;
    if (req.type === "create_runtime") fs.writeFileSync("gpu", String(req.gpu_osr));
    const fail = req.type === "create_runtime" && req.url?.includes("reject.test");
    const respond = () => fs.writeSync(1, JSON.stringify({
      type: "command_response", req_id: req.req_id, ok: !fail,
      payload: { hints: [] }, error: fail ? "create rejected" : null,
    }) + "\n");
    if (req.type === "query_hints") {
      fs.writeFileSync("pending", "");
      const poll = setInterval(() => {
        if (!fs.existsSync("release")) return;
        clearInterval(poll);
        respond();
      }, 10);
    } else {
      respond();
    }
  }
});
process.stdin.on("end", () => process.exit(0));
