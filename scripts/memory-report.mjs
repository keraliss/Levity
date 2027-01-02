import { existsSync, readFileSync } from "node:fs";
import { homedir } from "node:os";
import { join } from "node:path";

const dir = join(homedir(), "Library/Logs/dev.levity.desktop");
const files =
  process.argv.length > 2
    ? process.argv.slice(2)
    : ["memory.previous.jsonl", "memory.jsonl"].map((name) => join(dir, name)).filter(existsSync);
const sessions = new Map();
for (const file of files) {
  for (const line of readFileSync(file, "utf8").split("\n")) {
    if (!line) continue;
    let row;
    try {
      row = JSON.parse(line);
    } catch {
      console.warn("Skipped a partial memory record.");
      continue;
    }
    if (!sessions.has(row.session)) sessions.set(row.session, []);
    sessions.get(row.session).push(row);
  }
}
if (!sessions.size) console.log("No samples yet. Open the memory-probe build and wait 10 seconds.");

const mb = (n) => (n == null ? "–" : Math.round(n / 1e6));
for (const rows of sessions.values()) {
  const valid = rows.filter((r) => Number.isFinite(r.total));
  const idle = valid.filter((r) => r.idle);
  console.log(
    new Date(rows[0].time * 1000).toLocaleString(),
    rows[0].version,
    "·",
    valid.length,
    "samples in MB ·",
    rows.length - valid.length,
    "incomplete",
  );
  if (!valid.length) continue;
  const markers = new Map();
  const mark = (label, row) => {
    if (row) markers.set(row, [markers.get(row), label].filter(Boolean).join(", "));
  };
  mark("first", valid[0]);
  mark("first idle", idle[0]);
  for (const hours of [1, 4, 8, 12, 24]) {
    mark(
      `idle ≥${hours}h`,
      idle.find((r) => r.seconds >= hours * 3600),
    );
  }
  mark("last idle", idle.at(-1));
  mark(
    "peak",
    valid.reduce((a, b) => (a.total >= b.total ? a : b)),
  );
  mark("latest", valid.at(-1));
  console.table(
    [...markers.keys()]
      .sort((a, b) => a.seconds - b.seconds)
      .map((r) => ({
        marker: markers.get(r),
        minutes: Math.floor(r.seconds / 60),
        total: mb(r.total),
        native: mb(r.bytes.native),
        page: mb(r.bytes.webcontent),
        GPU: mb(r.bytes.gpu),
        network: mb(r.bytes.networking),
        windows: r.windows ?? "–",
        chats: r.chats ?? "–",
        busy: r.busy ?? "–",
        terminals: r.terminals ?? "–",
        voice: r.voice ?? "–",
      })),
  );
  if (idle.length) {
    const sorted = idle.map((r) => r.total).sort((a, b) => a - b);
    const middle = Math.floor(sorted.length / 2);
    const median = sorted.length % 2 ? sorted[middle] : (sorted[middle - 1] + sorted[middle]) / 2;
    console.log(
      "Idle samples at or below 200 MB",
      sorted.filter((n) => n <= 200e6).length,
      "of",
      idle.length,
      "· median",
      mb(median),
      "· p95",
      mb(sorted[Math.ceil(sorted.length * 0.95) - 1]),
      "· last minus first",
      idle.length > 1 ? mb(idle.at(-1).total - idle[0].total) : "–",
    );
  } else console.log("No idle samples yet.");
}
