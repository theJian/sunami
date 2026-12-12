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
    gpu_osr: false,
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
    const req = JSON.parse(line) as { type?: string };
    if (req.type === "shutdown") {
      process.exit(0);
    }
  }
});
process.stdin.on("end", () => process.exit(0));
