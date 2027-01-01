import { call, type Entry } from "./ipc";

type Walk = {
  files: Entry[] | null;
  stale: boolean;
  running?: Promise<Entry[]>;
};
const cache = new Map<string, Walk>();

/** Closing a project releases its index, including any refresh in flight. */
export function forgetFiles(folder?: string) {
  if (folder === undefined) cache.clear();
  else cache.delete(folder);
}

async function walk(projectPath: string): Promise<Entry[]> {
  const files: Entry[] = [];
  const queue = [""];
  while (queue.length && files.length < 10000) {
    const entries = await call<Entry[]>("list_files", {
      path: queue.shift()!,
      projectPath,
    });
    for (const e of entries) {
      if (e.directory) queue.push(e.path);
      else files.push(e);
    }
  }
  return files;
}

/**
 * Every file in the open folder (max 10k), cached per folder. A stale cache
 * is returned at once and refreshed in the background.
 */
export function folderFiles(folder: string): Promise<Entry[]> {
  const entry = cache.get(folder) ?? { files: null, stale: true };
  cache.set(folder, entry);
  if (entry.stale && !entry.running) {
    entry.running = walk(folder).then(
      (files) => {
        entry.files = files;
        entry.stale = false;
        entry.running = undefined;
        return files;
      },
      (e) => {
        entry.running = undefined;
        throw e;
      },
    );
  }
  if (entry.files) return Promise.resolve(entry.files);
  return entry.running!;
}

/** Files changed on disk: refresh the walk next time it is needed. */
export function invalidateFiles(folder?: string) {
  if (folder) {
    const entry = cache.get(folder);
    if (entry) entry.stale = true;
  } else cache.forEach((entry) => (entry.stale = true));
}

/** Subsequence match score (higher is better), or -1 when it doesn't match. */
export function fuzzyScore(query: string, path: string) {
  if (!query) return 0;
  const q = query.toLowerCase();
  const p = path.toLowerCase();
  const base = p.lastIndexOf("/") + 1;
  const direct = p.indexOf(q);
  if (direct >= 0)
    return 1000 - direct - p.length / 100 + (direct >= base ? 500 : 0);
  let score = 0;
  let at = 0;
  let run = 0;
  for (const ch of q) {
    const found = p.indexOf(ch, at);
    if (found < 0) return -1;
    run = found === at ? run + 1 : 0;
    score += 10 + run * 5 - Math.min(found - at, 10);
    if (found >= base) score += 3;
    at = found + 1;
  }
  return score - p.length / 100;
}

export function fuzzyFilter<T>(
  items: T[],
  query: string,
  key: (item: T) => string,
  limit = 50,
) {
  if (!query) return items.slice(0, limit);
  return items
    .map((item) => ({ item, score: fuzzyScore(query, key(item)) }))
    .filter((m) => m.score >= 0)
    .sort((a, b) => b.score - a.score)
    .slice(0, limit)
    .map((m) => m.item);
}

const lineBreak = /\r\n?|\n/g;

/** Text with LF line endings, exactly as the editor normalises it. */
export const toLf = (text: string) => text.replace(/\r\n?/g, "\n");

/**
 * LF text from the editor with the line endings of the file on disk. In a file
 * with mixed endings, unchanged lines before and after the edit keep theirs.
 */
export function withEndings(text: string, disk: string) {
  if (!disk.includes("\r")) return text;
  const ends = disk.match(lineBreak)!;
  const count = (end: string) => ends.filter((e) => e === end).length;
  const common = ["\r\n", "\n", "\r"].sort((a, b) => count(b) - count(a))[0];
  if (count(common) === ends.length) return text.replace(/\n/g, common);
  const before = disk.split(lineBreak);
  const after = text.split("\n");
  const most = Math.min(before.length, after.length);
  let head = 0;
  while (head < most && before[head] === after[head]) head++;
  let tail = 0;
  while (
    tail < most - head &&
    before[before.length - 1 - tail] === after[after.length - 1 - tail]
  )
    tail++;
  return after
    .map((line, i) => {
      if (i === after.length - 1) return line;
      const at =
        i < head
          ? i
          : i >= after.length - tail
            ? i - after.length + before.length
            : -1;
      return line + (ends[at] ?? common);
    })
    .join("");
}
