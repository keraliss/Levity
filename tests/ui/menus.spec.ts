import { test, expect, type Page } from "@playwright/test";
import { mockDesktop } from "./mock";

const box = (page: Page) =>
  page.getByRole("textbox", { name: "Message", exact: true });

/** What is wrong with the open menu, if anything: outside the window, or cut off or covered. */
const problems = (page: Page, menu: string) =>
  page.locator(menu).evaluate((el) => {
    const r = el.getBoundingClientRect();
    const found: string[] = [];
    if (
      r.top < 0 ||
      r.left < 0 ||
      r.right > innerWidth ||
      r.bottom > innerHeight
    )
      found.push(`outside the window: ${JSON.stringify(r)}`);
    if (r.height < 60) found.push(`only ${r.height}px high`);
    if (el.scrollWidth > el.clientWidth) found.push("wider than its frame");
    for (const x of [r.left + 14, r.right - 14])
      for (const y of [r.top + 4, r.bottom - 4]) {
        const hit = document.elementFromPoint(x, y);
        if (!el.contains(hit)) found.push(`covered by ${hit?.className}`);
      }
    return found;
  });

async function pasteImage(page: Page) {
  await box(page).evaluate(async (el) => {
    const canvas = document.createElement("canvas");
    const blob = await new Promise<Blob>((r) =>
      canvas.toBlob((b) => r(b!), "image/png"),
    );
    const data = new DataTransfer();
    data.items.add(new File([blob], "a.png", { type: "image/png" }));
    el.dispatchEvent(
      new ClipboardEvent("paste", {
        clipboardData: data,
        bubbles: true,
        cancelable: true,
      }),
    );
  });
  await expect(
    page.locator(".composer .thumb").filter({ visible: true }),
  ).toHaveCount(1);
}

const long = "A long message that wraps over many lines in the box. ".repeat(
  40,
);

for (const [width, height] of [
  [1440, 940],
  [1100, 700],
  [960, 640],
])
  for (const text of ["", long])
    test(`menus fit at ${width}x${height} with ${text ? "a long" : "no"} message`, async ({
      page,
    }) => {
      await page.setViewportSize({ width, height });
      await mockDesktop(page);
      await page.goto("/");
      await page.evaluate(
        () => ((window as any).__test.contextTokens = 120000),
      );
      await expect(box(page)).toBeEnabled();
      await box(page).fill("hello");
      await box(page).press("Enter");
      await expect(page.locator(".msg-assistant").last()).toBeVisible();
      await expect(page.getByRole("button", { name: "Stop" })).toHaveCount(0);

      const fits = async (button: string, menu: string) => {
        const opener = page.locator(button).filter({ visible: true }).last();
        for (const leave of ["Escape", "click"]) {
          await opener.click();
          await expect(page.locator(menu)).toBeVisible();
          expect(await problems(page, menu), menu).toEqual([]);
          if (leave === "Escape") await page.keyboard.press("Escape");
          else
            await page.locator(".topbar").click({ position: { x: 5, y: 5 } });
          await expect(page.locator(menu)).toHaveCount(0);
        }
      };
      await page.locator(".msg-assistant").last().hover();
      await fits(".handoff-button", ".handoff-menu");

      const fill = async () => {
        await box(page).fill(text);
        if (text) await pasteImage(page);
      };
      await fill();
      // The buttons stay above the terminal, however long the message is.
      const [send, panel] = await Promise.all(
        [".composer .send", ".chat-area"].map((part) =>
          page.locator(part).filter({ visible: true }).first().boundingBox(),
        ),
      );
      expect(send!.y + send!.height).toBeLessThan(panel!.y + panel!.height);
      await fits("[aria-label='Team Mode']", ".team-options");
      await fits(".usage-meter", ".usage-pop");
      await fits(".review-ai-btn", ".review-dropdown");
      for (const trigger of ["@", "/"]) {
        await box(page).fill(trigger === "@" ? text + " @" : "/");
        await expect(page.locator(".composer-menu")).toBeVisible();
        await expect(
          page.locator(".composer-menu button").first(),
        ).toBeVisible();
        expect(await problems(page, ".composer-menu"), trigger).toEqual([]);
      }
      await box(page).fill("");

      await page
        .getByRole("button", { name: "New agent", exact: true })
        .click();
      await page.getByRole("button", { name: "New Local" }).click();
      await expect(box(page)).toBeEnabled();
      await fill();
      await fits(".composer .model-pill", ".model-menu");
      await fits("[aria-label='Team Mode']", ".team-options");

      // Nothing in the row below the message is cut off or on top of its neighbour.
      const crowded = await page.evaluate(() => {
        const row = [...document.querySelectorAll(".composer-tools")].find(
          (e) => e.getClientRects().length,
        )!;
        const edge = row.getBoundingClientRect();
        const items = [...row.children]
          .filter((e) => e.getClientRects().length)
          .map((e) => [e.className, e.getBoundingClientRect()] as const);
        return items.flatMap(([name, a], i) => [
          ...(a.right > edge.right + 1 ? [name + " sticks out"] : []),
          ...items
            .slice(i + 1)
            .filter(
              ([, b]) =>
                a.right > b.left + 1 &&
                b.right > a.left + 1 &&
                a.bottom > b.top + 1 &&
                b.bottom > a.top + 1,
            )
            .map(([other]) => `${name} covers ${other}`),
        ]);
      });
      expect(crowded).toEqual([]);
    });

test("a menu belongs to its tab and keeps the keyboard", async ({ page }) => {
  await mockDesktop(page);
  await page.goto("/");
  await box(page).fill("look at @");
  await expect(page.locator(".composer-menu")).toBeVisible();
  await expect(box(page)).toBeFocused();
  await page.getByRole("button", { name: "New agent", exact: true }).click();
  await page.getByRole("button", { name: "New Codex" }).click();
  await expect(page.locator(".composer-menu")).toBeHidden();

  const team = page.getByRole("button", { name: "Team Mode", exact: true });
  await team.click();
  await page.keyboard.press("Tab");
  await expect(
    page.getByRole("switch", { name: "All projects" }),
  ).toBeFocused();
  await page.keyboard.press("Escape");
  await expect(team).toBeFocused();
});
