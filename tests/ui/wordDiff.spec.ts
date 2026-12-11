import { expect, test } from "@playwright/test";
import {
  hunkWordRanges,
  markHtml,
  wordDiff,
  type Range,
} from "../../ui/wordDiff";

const pick = (s: string, rs: Range[]) => rs.map(([a, b]) => s.slice(a, b));

test("torproject example marks only the edited fragments", () => {
  const a =
    "url=https://dist.torproject.org/torbrowser/$TOR_BROWSER_VERSION/$archive";
  const b =
    "url=https://archive.torproject.org/tor-package-archive/torbrowser/$TOR_BROWSER_VERSION/$archive";
  const d = wordDiff(a, b)!;
  expect(pick(a, d.old)).toEqual(["dist"]);
  expect(pick(b, d.new)).toHaveLength(2);
  expect(pick(b, d.new)[0]).toBe("archive");
  expect(pick(b, d.new)[1]).toMatch(/^\/?tor-package-archive\/?$/);
});

test("dissimilar, identical and huge lines skip intra-line marks", () => {
  expect(
    wordDiff("alpha beta gamma delta", "one two three four five"),
  ).toBeNull();
  expect(wordDiff("same", "same")).toBeNull();
  expect(wordDiff("a ".repeat(1500), "b ".repeat(1500))).toBeNull();
});

test("short lines diff by character", () => {
  const d = wordDiff("value = 1;", "value = 2;")!;
  expect(pick("value = 1;", d.old)).toEqual(["1"]);
});

test("pairs del/add runs by index and leaves extras whole", () => {
  const m = hunkWordRanges([
    { kind: "context", text: "x" },
    { kind: "del", text: "let total = price * qty;" },
    { kind: "del", text: "removed entirely line here" },
    { kind: "add", text: "let total = cost * qty;" },
  ]);
  expect([...m.keys()].sort()).toEqual([1, 3]);
});

test("markHtml keeps highlight tags and entities intact", () => {
  const html = '<span class="k">a&lt;b</span> cd';
  const out = markHtml(html, [[1, 4]], "m");
  expect(out).toBe(
    '<span class="k">a<span class="m">&lt;b</span></span><span class="m"> </span>cd',
  );
});
