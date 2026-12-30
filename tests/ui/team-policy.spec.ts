import { test, expect } from "@playwright/test";
import { read, restrict, type Project } from "../../ui/chat/teamPolicy";

test("new projects and invalid preferences share nothing", () => {
  for (const raw of [
    null,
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
