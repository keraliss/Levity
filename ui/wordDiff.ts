// Intra-line (word-level) diffing for the diff viewer.

/** Half-open character range [start, end) within a line. */
export type Range = [number, number];
export type WordDiff = { old: Range[]; new: Range[] };

export const MAX_LINE = 2000;
const MIN_SHARED = 0.4;
const SHORT_LINE = 12;
const MAX_CELLS = 1_500_000;

/** Words, runs of whitespace, and single punctuation characters. */
export function tokenize(s: string): string[] {
  return s.match(/[\p{L}\p{N}_]+|\s+|[\s\S]/gu) ?? [];
}

function lcsFlags(a: string[], b: string[]) {
  // Returns which tokens on each side are part of the common subsequence.
  const keepA = new Array<boolean>(a.length).fill(false);
  const keepB = new Array<boolean>(b.length).fill(false);
  let pre = 0;
  while (pre < a.length && pre < b.length && a[pre] === b[pre]) pre++;
  let suf = 0;
  while (
    suf < a.length - pre &&
    suf < b.length - pre &&
    a[a.length - 1 - suf] === b[b.length - 1 - suf]
  )
    suf++;
  for (let i = 0; i < pre; i++) keepA[i] = keepB[i] = true;
  for (let i = 0; i < suf; i++)
    keepA[a.length - 1 - i] = keepB[b.length - 1 - i] = true;
  const n = a.length - pre - suf;
  const m = b.length - pre - suf;
  if (n > 0 && m > 0) {
    if (n * m > MAX_CELLS) return null;
    const w = m + 1;
    const dp = new Uint16Array((n + 1) * w);
    for (let i = n - 1; i >= 0; i--)
      for (let j = m - 1; j >= 0; j--)
        dp[i * w + j] =
          a[pre + i] === b[pre + j]
            ? dp[(i + 1) * w + j + 1] + 1
            : Math.max(dp[(i + 1) * w + j], dp[i * w + j + 1]);
    let i = 0;
    let j = 0;
    while (i < n && j < m) {
      if (a[pre + i] === b[pre + j]) {
        keepA[pre + i] = keepB[pre + j] = true;
        i++;
        j++;
      } else if (dp[(i + 1) * w + j] >= dp[i * w + j + 1]) i++;
      else j++;
    }
  }
  return { keepA, keepB };
}

/** Turn per-token "kept" flags into merged character ranges of changes. */
function changedRanges(tokens: string[], keep: boolean[]): Range[] {
  const changed = keep.map((k) => !k);
  // Bridge a single tiny unchanged token sitting between two changes.
  for (let i = 1; i < tokens.length - 1; i++)
    if (
      !changed[i] &&
      changed[i - 1] &&
      changed[i + 1] &&
      tokens[i].length <= 2
    )
      changed[i] = true;
  const out: Range[] = [];
  let pos = 0;
  tokens.forEach((t, i) => {
    if (changed[i]) {
      const last = out[out.length - 1];
      if (last && last[1] === pos) last[1] = pos + t.length;
      else out.push([pos, pos + t.length]);
    }
    pos += t.length;
  });
  return out;
}

/**
 * Which parts of two lines differ. Null when the lines are too long or too
 * dissimilar for intra-line highlighting to help (or are identical).
 */
export function wordDiff(a: string, b: string): WordDiff | null {
  if (a === b || a.length > MAX_LINE || b.length > MAX_LINE) return null;
  const chars = Math.min(a.length, b.length) <= SHORT_LINE;
  const ta = chars ? Array.from(a) : tokenize(a);
  const tb = chars ? Array.from(b) : tokenize(b);
  const flags = lcsFlags(ta, tb);
  if (!flags) return null;
  const shared = ta.reduce((n, t, i) => n + (flags.keepA[i] ? t.length : 0), 0);
  if (shared < MIN_SHARED * Math.max(a.length, b.length)) return null;
  return {
    old: changedRanges(ta, flags.keepA),
    new: changedRanges(tb, flags.keepB),
  };
}

/**
 * For a hunk's lines, the changed ranges of each paired del/add line, keyed by
 * line index. Runs of dels pair with the following run of adds, line i to i.
 */
export function hunkWordRanges(
  lines: { kind: "context" | "add" | "del"; text: string }[],
): Map<number, Range[]> {
  const out = new Map<number, Range[]>();
  let i = 0;
  while (i < lines.length) {
    if (lines[i].kind !== "del") {
      i++;
      continue;
    }
    const d0 = i;
    while (i < lines.length && lines[i].kind === "del") i++;
    const a0 = i;
    while (i < lines.length && lines[i].kind === "add") i++;
    const n = Math.min(a0 - d0, i - a0);
    for (let k = 0; k < n; k++) {
      const wd = wordDiff(lines[d0 + k].text, lines[a0 + k].text);
      if (wd) {
        out.set(d0 + k, wd.old);
        out.set(a0 + k, wd.new);
      }
    }
  }
  return out;
}

export const escapeHtml = (s: string) =>
  s.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;");

const entity = /^&(?:#\d+|#x[0-9a-f]+|[a-z]+);/i;

/**
 * Wrap the given character ranges (offsets into the decoded text) of an HTML
 * string in <span class="cls">, nested inside any existing tags, so syntax
 * highlight markup is preserved.
 */
export function markHtml(html: string, ranges: Range[], cls: string): string {
  if (!ranges.length) return html;
  let out = "";
  let pos = 0; // decoded text offset
  let i = 0;
  let open = false;
  const inRange = (p: number) => ranges.some(([s, e]) => p >= s && p < e);
  const setOpen = (want: boolean) => {
    if (want === open) return;
    out += want ? `<span class="${cls}">` : "</span>";
    open = want;
  };
  while (i < html.length) {
    if (html[i] === "<") {
      const end = html.indexOf(">", i);
      const tag = html.slice(i, end + 1);
      setOpen(false); // never let a mark span straddle a tag boundary
      out += tag;
      i = end + 1;
      continue;
    }
    let unit = html[i];
    if (unit === "&") {
      const m = entity.exec(html.slice(i, i + 12));
      if (m) unit = m[0];
    }
    setOpen(inRange(pos));
    out += unit;
    pos += 1;
    i += unit.length;
  }
  setOpen(false);
  return out;
}
