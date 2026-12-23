import { expect, test, type Page } from "@playwright/test";
import { mockDesktop } from "./mock";

const message = (page: Page) =>
  page.getByRole("textbox", { name: "Message", exact: true });
const calls = (page: Page, command: string) =>
  page.evaluate(
    (c) =>
      (window as any).__test.calls
        .filter((x: any) => x.command === c)
        .map((x: any) => x.args),
    command,
  );
const send = (page: Page, ...events: any[]) =>
  page.evaluate(
    (list) => list.forEach((e: any) => (window as any).__test.send(e)),
    events,
  );
/** A Claude chat mid-turn; the test plays the CLI from here. */
async function claude(page: Page) {
  await mockDesktop(page);
  await page.goto("/");
  await message(page).fill("stuck");
  await message(page).press("Enter");
  await expect(page.locator(".chat-working")).toBeVisible();
  await expect
    .poll(() => page.evaluate(() => Boolean((window as any).__test.send)))
    .toBe(true);
}
const task = (over: object = {}) => ({
  id: "t1",
  callId: "bg",
  kind: "agent",
  title: "Audit the parser",
  agentType: "Explore",
  toolUses: 3,
  tokens: 12400,
  background: true,
  status: "running",
  activity: "Running cargo test",
  startedAt: Date.now() - 65_000,
  ...over,
});
const launch = [
  {
    type: "tool_call",
    callId: "bg",
    name: "Agent",
    args: { description: "Audit the parser", subagent_type: "Explore" },
    summary: "Explore: Audit the parser",
  },
  { type: "tasks", tasks: [task()] },
  {
    type: "tool_result",
    callId: "bg",
    output: "Running in the background…",
    status: "running",
  },
  { type: "assistant_start", id: "a1" },
  { type: "delta", id: "a1", text: "Launched it." },
  { type: "assistant_end", id: "a1" },
  { type: "turn_end", ms: 900 },
  { type: "state", state: "idle" },
];
const question = (questions: any[]) => [
  {
    type: "approval",
    callId: "q1",
    name: "AskUserQuestion",
    args: { questions },
    summary: questions[0].question,
  },
  { type: "state", state: "waiting" },
];
const color = {
  question: "Which color?",
  header: "Color",
  multiSelect: false,
  options: [
    { label: "Red", description: "Warm" },
    { label: "Blue", description: "Calm" },
  ],
};
const fruit = {
  question: "Which fruits?",
  header: "Fruits",
  multiSelect: true,
  options: [{ label: "Apple" }, { label: "Pear" }, { label: "Fig" }],
};

test("a background agent stays visible after the turn and reports by itself", async ({
  page,
}) => {
  await claude(page);
  await send(page, ...launch);
  const tray = page.getByRole("region", { name: "Agents" });
  await expect(tray).toContainText("1 agent running");
  await expect(tray).toContainText("Audit the parser");
  await expect(tray).toContainText("Running cargo test");
  await expect(tray).toContainText("3 tool calls · 12.4k tokens · 1m");
  // The turn is over, the agent is not.
  await expect(page.locator(".chat-working")).toHaveCount(0);
  await expect(page.locator(".work-note")).toHaveText("1 agent still running");
  await expect(page.locator(".footer-agents")).toContainText("1 in background");

  // It finishes and Claude answers, with nothing sent by the user.
  await send(
    page,
    {
      type: "tasks",
      tasks: [task({ status: "completed", endedAt: Date.now() })],
    },
    {
      type: "tool_result",
      callId: "bg",
      output: "Two bugs found",
      status: "ok",
    },
    { type: "state", state: "working" },
    { type: "wake", text: "Agent finished: Audit the parser" },
    { type: "assistant_start", id: "a2" },
    { type: "delta", id: "a2", text: "The audit found two bugs." },
  );
  await expect(page.locator(".chat-working")).toBeVisible();
  await expect(page.locator(".msg-wake")).toHaveText(
    "Agent finished: Audit the parser",
  );
  await expect(page.locator(".footer-agents")).toContainText("1 working");
  await send(
    page,
    { type: "assistant_end", id: "a2" },
    { type: "turn_end", ms: 700 },
    { type: "state", state: "idle" },
  );
  // Both answers stay answers; the first is not folded into the work.
  await expect(page.locator(".msg-assistant.final")).toHaveText([
    /Launched it\./,
    /The audit found two bugs\./,
  ]);
  await expect(tray).toContainText("1 agent finished");
  expect(await calls(page, "chat_send")).toHaveLength(1);
  await tray.getByRole("button", { name: "Clear finished agents" }).click();
  await expect(tray).toHaveCount(0);
});

test("an agent can be shown and stopped from the list", async ({ page }) => {
  await claude(page);
  await send(page, ...launch);
  const tray = page.getByRole("region", { name: "Agents" });
  await expect(page.locator(".tool-row.subagent")).toHaveCount(0);
  await tray.getByTitle("Show in the chat").click();
  await expect(page.locator(".tool-row.subagent.open")).toBeInViewport();
  await tray.getByRole("button", { name: "Stop Audit the parser" }).click();
  await expect(tray).toContainText("Stopping…");
  expect(await calls(page, "chat_stop_task")).toEqual([
    { id: "chat-1", taskId: "t1" },
  ]);
});

test("a background agent's approval can be answered between turns", async ({
  page,
}) => {
  await claude(page);
  await send(
    page,
    ...launch,
    {
      type: "approval",
      callId: "in1",
      name: "Bash",
      args: { command: "rm -rf build" },
      summary: "$ rm -rf build",
      parent: "bg",
      always: "Bash(rm:*)",
    },
    { type: "state", state: "waiting" },
  );
  const card = page.getByRole("group", { name: "Agent approval" });
  await expect(card).toContainText("Audit the parser wants to use Bash");
  await expect(card).toContainText("rm -rf build");
  await card.getByRole("button", { name: "Always allow" }).click();
  await expect(card).toHaveCount(0);
  expect(await calls(page, "chat_approve")).toEqual([
    { id: "chat-1", callId: "in1", allow: true, always: true },
  ]);
});

test("a question gets a card with options, and the answer is sent", async ({
  page,
}) => {
  await claude(page);
  await send(page, ...question([color]));
  const card = page.getByRole("group", { name: "Question from Claude" });
  await expect(card).toContainText("Which color?");
  await expect(page.locator(".chat-working")).toContainText(
    "Waiting for your answer",
  );
  await expect(
    card.getByRole("button", { name: "Send answer" }),
  ).toBeDisabled();
  // Keyboard only: a number chooses, Enter sends.
  await expect(card).toBeFocused();
  await page.keyboard.press("2");
  await expect(card.getByRole("radio", { name: /Blue/ })).toBeChecked();
  await page.keyboard.press("Enter");
  await expect(card).toHaveCount(0);
  expect(await calls(page, "chat_approve")).toEqual([
    {
      id: "chat-1",
      callId: "q1",
      allow: true,
      answers: { "Which color?": "Blue" },
    },
  ]);
  // The transcript keeps the question with its answer.
  await send(page, {
    type: "tool_call",
    callId: "q1",
    name: "AskUserQuestion",
    args: { questions: [color], answers: { "Which color?": "Blue" } },
    summary: "Which color?",
  });
  await expect(page.locator(".question-answer")).toHaveText("Blue");
});

test("several questions, multiple choice and a free answer", async ({
  page,
}) => {
  await claude(page);
  await send(page, ...question([color, fruit]));
  const card = page.getByRole("group", { name: "Question from Claude" });
  await card.getByRole("textbox", { name: "Other answer" }).fill("Teal");
  await card.getByRole("button", { name: "Next" }).click();
  await expect(card).toContainText("Which fruits?");
  await card.getByRole("checkbox", { name: /Fig/ }).click();
  await card.getByRole("checkbox", { name: /Apple/ }).click();
  await card.getByRole("button", { name: "Send answer" }).click();
  expect((await calls(page, "chat_approve"))[0].answers).toEqual({
    "Which color?": "Teal",
    "Which fruits?": "Apple, Fig",
  });
});

test("typing in the composer answers the question; Escape dismisses it", async ({
  page,
}) => {
  await claude(page);
  await send(page, ...question([color]));
  await message(page).fill("Something greenish");
  await message(page).press("Enter");
  await expect(message(page)).toHaveValue("");
  expect((await calls(page, "chat_approve"))[0].answers).toEqual({
    "Which color?": "Something greenish",
  });
  await expect(page.locator(".composer-queue")).toHaveCount(0);

  await send(page, ...question([fruit]));
  await page.getByRole("group", { name: "Question from Claude" }).focus();
  await page.keyboard.press("Escape");
  const last = (await calls(page, "chat_approve"))[1];
  expect(last.allow).toBe(false);
  expect(last.message).toContain("closed the question");
  // Dismissing a question does not stop the turn.
  expect(await calls(page, "chat_stop")).toHaveLength(0);
});

test("a plan is shown for approval and can be sent back with feedback", async ({
  page,
}) => {
  await claude(page);
  const plan = (callId: string) => [
    {
      type: "approval",
      callId,
      name: "ExitPlanMode",
      args: { plan: "1. **Refactor** the parser\n2. Add tests" },
      summary: "Plan ready",
    },
    { type: "state", state: "waiting" },
  ];
  await send(page, { type: "mode", mode: "plan" }, ...plan("p1"));
  await expect(page.getByLabel("Permission mode")).toHaveValue("plan");
  const card = page.getByRole("group", { name: "Plan from Claude" });
  await expect(card.locator("strong")).toHaveText("Refactor");
  await card.getByRole("textbox", { name: "Plan feedback" }).fill("No tests");
  await card.getByRole("button", { name: "Send feedback" }).click();
  await send(page, ...plan("p2"));
  await card.getByRole("button", { name: /^Approve ·/ }).click();
  const [back, approved] = await calls(page, "chat_approve");
  expect(back.allow).toBe(false);
  expect(back.message).toContain("No tests");
  expect(approved.allow).toBe(true);
  expect(approved.mode).not.toBe("plan");
  await send(
    page,
    { type: "mode", mode: approved.mode },
    { type: "tool_result", callId: "p2", output: "approved", status: "ok" },
  );
  await expect(page.locator(".plan-toggle")).toHaveText([
    "PlanSent back",
    "PlanApproved",
  ]);
  await expect(page.getByLabel("Permission mode")).toHaveValue(approved.mode);
});

test("a message sent just as the agent wakes up is queued, not lost", async ({
  page,
}) => {
  await claude(page);
  await send(page, ...launch);
  await page.evaluate(() => {
    const internals = (window as any).__TAURI_INTERNALS__;
    const invoke = internals.invoke;
    internals.invoke = (command: string, args: any) => {
      if (command === "chat_send") {
        internals.invoke = invoke;
        return Promise.reject("The agent is still working; stop it or wait");
      }
      return invoke(command, args);
    };
  });
  await message(page).fill("and one more thing");
  await message(page).press("Enter");
  await expect(page.locator(".queue-chip")).toContainText("and one more thing");
  await expect(page.locator(".msg-user")).toHaveCount(1);
  await send(
    page,
    { type: "turn_end", ms: 100 },
    { type: "state", state: "idle" },
  );
  await expect
    .poll(async () => (await calls(page, "chat_send")).map((c: any) => c.text))
    .toEqual(["stuck", "and one more thing"]);
});
