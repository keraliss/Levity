import { test, expect, type Page } from "@playwright/test";
import { mockDesktop } from "./mock";

const message = (page: Page) =>
  page.getByRole("textbox", { name: "Message", exact: true });
const emit = (page: Page, event: unknown) =>
  page.evaluate((event) => (window as any).__test.send(event), event);
const style = (page: Page, selector: string, prop: string) =>
  page
    .locator(selector)
    .first()
    .evaluate((el, prop) => getComputedStyle(el).getPropertyValue(prop), prop);

/** A Claude turn that hangs so each test can stream its own events. */
async function start(page: Page) {
  await mockDesktop(page);
  await page.goto("/");
  await expect(message(page)).toBeEnabled();
  await message(page).fill("stuck turn");
  await message(page).press("Enter");
  await expect(page.locator(".working-status")).toContainText("Retrying");
}

const toolCall = (callId: string, name: string, args: object, summary = "") =>
  emit(page_, { type: "tool_call", callId, name, args, summary });
let page_: Page;

async function turn(page: Page, done: boolean) {
  page_ = page;
  await emit(page, { type: "assistant_start", id: "n1" });
  await emit(page, {
    type: "delta",
    id: "n1",
    text: "I'll read the helper first.",
  });
  await emit(page, { type: "assistant_end", id: "n1" });
  await toolCall(
    "t1",
    "Read",
    { file_path: "/tmp/sample/src/main.rs" },
    "src/main.rs",
  );
  await emit(page, {
    type: "tool_result",
    callId: "t1",
    output: "fn main() {}",
    status: "ok",
  });
  await toolCall("t2", "Bash", { command: "cargo test" }, "cargo test");
  await emit(page, {
    type: "tool_result",
    callId: "t2",
    output: "3 passed",
    status: "ok",
  });
  await emit(page, { type: "assistant_start", id: "n2" });
  await emit(page, { type: "delta", id: "n2", text: "All **3 tests** pass." });
  await emit(page, { type: "assistant_end", id: "n2" });
  if (done) {
    await emit(page, { type: "turn_end", ms: 130000 });
    await emit(page, { type: "state", state: "idle" });
  }
}

test("reasoning is muted, open while streaming, and folds once the answer starts", async ({
  page,
}) => {
  await start(page);
  await emit(page, { type: "assistant_start", id: "a1" });
  await emit(page, { type: "thinking", id: "a1", text: "Weigh the options." });
  const block = page.locator(".thinking");
  await expect(block).toContainText("Thinking");
  await expect(block.locator(".thinking-text")).toContainText("Weigh");
  const opacity = Number(await style(page, ".thinking-text", "opacity"));
  expect(opacity).toBeGreaterThan(0.4);
  expect(opacity).toBeLessThan(0.7);
  expect(
    parseFloat(await style(page, ".thinking-text", "font-size")),
  ).toBeLessThan(13.5);
  expect(await style(page, ".thinking-text", "border-left-width")).toBe("2px");

  await emit(page, { type: "delta", id: "a1", text: "The answer." });
  await expect(block.locator(".thinking-text")).toHaveCount(0);
  await expect(block).toContainText(/Thought/);
  await block.locator("button").click();
  await expect(block.locator(".thinking-text")).toBeVisible();
  await block.locator("button").click();
  await expect(block.locator(".thinking-text")).toHaveCount(0);
});

test("narration before tool calls is progress; the final text is not", async ({
  page,
}) => {
  await start(page);
  await turn(page, false);
  const progress = page.locator(".msg-assistant.progress");
  await expect(progress).toHaveCount(1);
  await expect(progress).toContainText("read the helper");
  await expect(
    page.locator(".work.running .work-body .msg-assistant.progress"),
  ).toHaveCount(1);
  await expect(page.locator(".work-body .tool-row")).toHaveCount(2);
  const final = page.locator(".msg-assistant.final");
  await expect(final).toHaveCount(1);
  await expect(final).toContainText("3 tests");
  await expect(page.locator(".work .msg-assistant.final")).toHaveCount(0);
  expect(
    parseFloat(await style(page, ".msg-assistant.progress", "font-size")),
  ).toBeLessThan(
    parseFloat(await style(page, ".msg-assistant.final", "font-size")),
  );
  expect(await style(page, ".msg-assistant.progress", "color")).not.toBe(
    await style(page, ".msg-assistant.final", "color"),
  );
});

test("a finished turn folds its work into a summary that expands", async ({
  page,
}) => {
  await start(page);
  await turn(page, true);
  const head = page.locator(".work-head");
  await expect(head).toHaveText("Worked for 2m 10s · 2 steps");
  await expect(head).toHaveAttribute("aria-expanded", "false");
  await expect(page.locator(".work-body")).toHaveCount(0);
  await expect(page.locator(".msg-assistant.final")).toContainText("3 tests");
  await head.click();
  await expect(page.locator(".work-body .tool-row")).toHaveCount(2);
  await expect(
    page.locator(".work-body .msg-assistant.progress"),
  ).toBeVisible();
  if (process.env.V6_SHOT) {
    await emit(page, {
      type: "thinking",
      id: "n1",
      text: "The helper is small; read it, run the tests, then report.",
    });
    await page.locator(".thinking button").first().click();
    await page.screenshot({ path: process.env.V6_SHOT });
  }
  await head.click();
  await expect(page.locator(".work-body")).toHaveCount(0);
});
