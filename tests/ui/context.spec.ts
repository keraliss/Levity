import { expect, test } from "@playwright/test";
import { diffContext, handoff, untrackedContext } from "../../ui/context";

test("short context stays intact and duplicate paths appear once", () => {
  expect(diffContext("small")).toBe("small");
  expect(handoff("Claude", "ok", "src/a\nsrc/a")).toMatch(
    /^Continue this work from Claude\..*\n\nFiles touched by Claude:\n- src\/a\n\nThe last answer of Claude:\n\nok$/,
  );
  expect(untrackedContext([])).toBe("");
});

test("a large first file cannot crowd out the remaining review", () => {
  const small = "diff --git a/auth b/auth\n+ check();";
  const review = diffContext(
    "diff --git a/lock b/lock\n" + "x".repeat(50000) + "\n" + small,
  );
  expect(review).toContain("Partial diff");
  expect(review).toContain("a/lock");
  expect(review).toContain(small);
  expect(review.length).toBeLessThanOrEqual(16000);
});

test("large prompts keep final results and avoid splitting emoji", () => {
  const files = Array.from({ length: 2000 }, (_, i) => "file-" + i);
  const result = handoff(
    "Codex",
    "Start" + "📁".repeat(10000) + "Final tests failed",
    files.join("\n"),
  );
  expect(result).toContain("Start");
  expect(result).toContain("Final tests failed");
  expect(result.length).toBeLessThan(12000);
  expect(() => encodeURIComponent(result)).not.toThrow();
  expect(untrackedContext(files).length).toBeLessThan(1850);
  const many = diffContext(files.map((p) => "diff --git " + p).join("\n"));
  expect(many.length).toBeLessThanOrEqual(16000);
  expect(many).toContain("file-1999");
});

test("tiny limits cannot expand a partial diff", () => {
  for (let size = 0; size < 120; size++)
    expect(diffContext("x".repeat(500), size).length).toBeLessThanOrEqual(size);
});
