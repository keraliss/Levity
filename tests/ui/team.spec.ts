import { test, expect } from "@playwright/test";
import { mockDesktop, calls } from "./mock";

test("Solo applies to one message and restores the project team", async ({
  page,
}) => {
  await mockDesktop(page);
  await page.goto("/");
  await page.getByRole("button", { name: "New agent", exact: true }).click();
  await page.getByRole("button", { name: "New Codex" }).click();
  const team = page.getByRole("button", { name: "Team Mode", exact: true });
  await team.click();
  const global = page.getByRole("switch", { name: "All projects" });
  const project = page.getByRole("switch", { name: "This project" });
  const gemini = page.getByRole("switch", { name: "Antigravity", exact: true });
  await expect(
    page.getByRole("switch", { name: /through Antigravity/ }),
  ).toBeChecked();
  await expect(page.getByRole("switch", { name: /Claude Code/ })).toBeChecked();
  await expect(gemini).toBeChecked();
  await gemini.click();
  await project.click();
  await expect(project).not.toBeChecked();
  await global.click();
  await expect(global).not.toBeChecked();
  await expect(project).toBeDisabled();
  await global.click();
  await expect(project).toBeEnabled();
  await expect(project).not.toBeChecked();
  await project.click();
  await expect(gemini).not.toBeChecked();
  await page.getByLabel("Team strategy").selectOption("economy");
  await page.getByRole("switch", { name: "Solo for next message" }).click();
  await team.click();
  const input = page.getByRole("textbox", { name: "Message", exact: true });
  for (const [index, helpers] of [[], ["claude"]].entries()) {
    await input.fill("hi " + index);
    await input.press("Enter");
    await expect
      .poll(async () => (await calls(page, "chat_send"))[index]?.args.team)
      .toEqual({ mode: "economy", helpers });
  }
});

for (const [lead, helpers] of [
  ["Claude", ["codex", "agy"]],
  ["Codex", ["claude", "agy"]],
  ["Antigravity", ["claude", "codex"]],
] as const) {
  test(`${lead} leads a team of the other agents`, async ({ page }) => {
    await mockDesktop(page);
    await page.goto("/");
    await page.getByRole("button", { name: "New agent", exact: true }).click();
    await page.getByRole("button", { name: `New ${lead}` }).click();
    await page.getByRole("button", { name: "Team Mode", exact: true }).click();
    const panel = page.getByRole("group", { name: / team$/ });
    await expect(panel).toBeInViewport({ ratio: 1 });
    await expect(panel).toContainText("They all write at the same time");
    for (const [id, name] of [
      ["claude", /Claude Code/],
      ["codex", /^Codex/],
      ["agy", /^Antigravity/],
    ] as const)
      await expect(panel.getByRole("switch", { name })).toHaveCount(
        (helpers as readonly string[]).includes(id) ? 1 : 0,
      );
    await page.keyboard.press("Escape");
    const input = page.getByRole("textbox", { name: "Message", exact: true });
    await input.fill("hi");
    await input.press("Enter");
    await expect
      .poll(async () => (await calls(page, "chat_send"))[0]?.args.team?.helpers)
      .toEqual(helpers);
  });
}
