import { expect, test } from "@playwright/test";
import type { UiItem } from "../../ui/chat/Message";
import { pageStart } from "../../ui/chat/pages";

test("paging a large chat preserves every complete turn, including wakeups", () => {
  const items: UiItem[] = [];
  for (let i = 0; i < 75; i++) {
    items.push(
      i % 2
        ? { type: "user", text: "go" }
        : { type: "notice", wake: true, level: "info", text: "ready" },
    );
    for (let j = 0; j < 29; j++)
      items.push({ type: "assistant", id: String(j), text: "progress" });
  }
  for (let end = items.length; end > 0;) {
    const start = pageStart(items, end);
    expect(end - start).toBe(Math.min(end, 150));
    end = start;
  }
});

test("a single long turn stays intact without forcing it onto the next page", () => {
  const user: UiItem = { type: "user", text: "go" };
  const items: UiItem[] = [
    user,
    ...Array<UiItem>(500).fill({ type: "assistant", id: "a", text: "working" }),
  ];
  expect(pageStart(items)).toBe(0);
  items.push(user);
  expect(pageStart(items)).toBe(501);
  expect(pageStart(Array(30).fill(user))).toBe(18);
  expect(pageStart([])).toBe(0);
});
