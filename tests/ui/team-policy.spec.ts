import { test, expect } from "@playwright/test";
import { read, restrict, type Project } from "../../ui/chat/teamPolicy";

test("all helpers start enabled unless the project already opted out", () => {
  expect(read(null)).toEqual({
    hosted: true,
    enabled: true,
    mode: "balanced",
    helpers: ["claude", "codex", "agy"],
  });
  for (const enabled of [true, false]) {
    const saved = { enabled, mode: "economy", helpers: [] };
    expect(read(JSON.stringify(saved))).toEqual(saved);
  }
});
test("invalid preferences share nothing", () => {
  for (const raw of [
    "{",
    '{"enabled":"no","helpers":["agy"],"mode":"parallel"}',
    '{"enabled":true,"helpers":["local"],"mode":"balanced"}',
  ]) {
    expect(read(raw)).toEqual({ enabled: true, helpers: [], mode: "balanced" });
  }
});
test("queued delegation can only narrow", () => {
  const original: Project = {
    enabled: true,
    helpers: ["agy"],
    mode: "parallel",
  };
  const current: Project = {
    enabled: true,
    helpers: ["claude", "agy"],
    mode: "economy",
  };
  expect(restrict(original, current)).toEqual({
    helpers: ["agy"],
    mode: "economy",
  });
  expect(restrict(current, original)).toEqual({
    helpers: ["agy"],
    mode: "economy",
  });
  expect(restrict(original, { ...current, enabled: false }).helpers).toEqual(
    [],
  );
  expect(restrict({ ...original, helpers: [] }, current).helpers).toEqual([]);
});

test("hosted access needs both initial and current project approval", () => {
  const fresh = read(null);
  const legacy = read('{"enabled":true,"mode":"balanced","helpers":["agy"]}');
  expect(restrict(fresh, fresh).hosted).toBe(true);
  for (const limited of [
    legacy,
    { ...fresh, hosted: false },
    { ...fresh, helpers: ["claude"] },
    { ...fresh, enabled: false, helpers: [] },
  ]) {
    expect(restrict(fresh, limited).hosted).toBeUndefined();
    expect(restrict(limited, fresh).hosted).toBeUndefined();
  }
});

test("Codex API needs explicit project opt-in at queue and send time", () => {
  const fresh = read(null);
  const paid = read(
    JSON.stringify({ ...fresh, helpers: ["codex", "codex-api"] }),
  );
  expect(restrict(paid, paid).helpers).toEqual(["codex", "codex-api"]);
  expect(restrict(paid, fresh).helpers).toEqual(["codex"]);
  expect(restrict(fresh, paid).helpers).toEqual(["codex"]);
});
