import { expect, test, type Page } from "@playwright/test";
import { calls, mockDesktop } from "./mock";

const send = (page: Page, ...events: any[]) =>
  page.evaluate(
    (list) => list.forEach((e: any) => (window as any).__test.send(e)),
    events,
  );
const helper = (over: object = {}) => ({
  id: "team-1",
  helper: "codex",
  title: "Login form",
  files: "ui/login",
  model: "default model, medium effort",
  toolUses: 2,
  status: "running",
  canStop: true,
  startedAt: Date.now() - 65_000,
  ...over,
});
const tests = (over: object = {}) =>
  helper({
    id: "team-2",
    helper: "agy",
    title: "Login tests",
    files: "tests/login.spec.ts",
    activity: "$ npm test",
    ...over,
  });
/** A Claude chat mid-turn; the test plays the CLI from here. */
async function lead(page: Page) {
  await mockDesktop(page);
  await page.goto("/");
  const input = page.getByRole("textbox", { name: "Message", exact: true });
  await input.fill("stuck");
  await input.press("Enter");
  await expect
    .poll(() => page.evaluate(() => Boolean((window as any).__test.send)))
    .toBe(true);
  return page.getByRole("region", { name: /^Team of/ });
}

test("the right panel shows who in the team does what", async ({ page }) => {
  const team = await lead(page);
  await expect(team).toHaveCount(0);
  await send(page, { type: "team", helpers: [helper()] });
  await send(page, {
    type: "team",
    helpers: [helper({ activity: "Edit ui/login/Form.tsx" }), tests()],
  });
  await expect(team.getByRole("status")).toHaveText("2 of 2 helpers working");
  await expect(team).toBeInViewport({ ratio: 1 });
  await expect(team.locator(".lead")).toContainText("Sharing out the work");
  const form = team.getByRole("listitem").filter({ hasText: "Login form" });
  await expect(form).toContainText("Codex · Edit ui/login/Form.tsx");
  await expect(form.locator("time")).toHaveText(/^1m \d+s$/);
  // Also without the right panel.
  await expect(page.getByRole("button", { name: "Team Mode" })).toHaveText(
    "2 working",
  );

  await send(page, {
    type: "tool_call",
    callId: "w",
    name: "mcp__levity__wait_agents",
    args: {},
    summary: "wait_agents",
  });
  await expect(team.locator(".lead")).toContainText("Waiting for helpers");
  await form.getByRole("button", { name: /Login form.*Codex/ }).click();
  await expect(form).toContainText("Changes only ui/login");

  await send(page, {
    type: "team",
    helpers: [
      helper({
        status: "completed",
        endedAt: Date.now(),
        report: "Built the **form**.",
      }),
      tests(),
    ],
  });
  await expect(team.getByRole("status")).toHaveText("1 of 2 helpers working");
  await expect(form).toContainText("Codex · Done");
  await expect(form.locator("strong")).toHaveText("form");
  await expect(form.getByRole("button", { name: /^Stop/ })).toHaveCount(0);

  // One helper can be stopped; the others go on.
  await team
    .getByRole("button", { name: "Stop Antigravity: Login tests" })
    .click();
  await expect(team).toContainText("Antigravity · Stopping…");
  expect((await calls(page, "chat_stop_task"))[0].args.taskId).toBe("team-2");
  await send(page, {
    type: "team",
    helpers: [
      helper({ status: "completed", endedAt: Date.now() }),
      tests({ status: "stopped", endedAt: Date.now() }),
    ],
  });
  await expect(team.getByRole("status")).toHaveText("1 done, 1 not finished");
  await expect(
    team.getByRole("button", { name: "Hide this team" }),
  ).toHaveCount(0);
  await send(
    page,
    { type: "turn_end", ms: 10 },
    { type: "state", state: "idle" },
  );
  await expect(team.locator(".lead")).toContainText("Done");
  await team.getByRole("button", { name: "Hide this team" }).click();
  await expect(team).toHaveCount(0);
});

test("a new message clears the last team", async ({ page }) => {
  const team = await lead(page);
  await send(page, { type: "team", helpers: [helper(), tests()] });
  await expect(team).toBeVisible();
  await send(page, { type: "user", text: "Next" });
  await expect(team).toHaveCount(0);
});
