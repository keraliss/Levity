import { expect, test } from "@playwright/test";
import { mockDesktop } from "./mock";
import { nextZoom, zoomAction, zoomPercent } from "../../ui/zoom";

test("zoom keys accept both plus variants and protect modified input", () => {
  const key = {
    key: "=",
    altKey: false,
    defaultPrevented: false,
    isComposing: false,
  };
  for (const [name, result] of Object.entries({
    "+": "in",
    "=": "in",
    "-": "out",
    "0": "reset",
  }))
    expect(zoomAction({ ...key, key: name }, true)).toBe(result);
  expect(zoomAction(key, false)).toBeUndefined();
  for (const flag of ["altKey", "isComposing", "defaultPrevented"])
    expect(zoomAction({ ...key, [flag]: true }, true)).toBeUndefined();
});
test("zoom is bounded and stored values are validated", () => {
  expect(nextZoom(150, "in")).toBe(150);
  expect(nextZoom(75, "out")).toBe(75);
  expect(nextZoom(135, "reset")).toBe(100);
  for (const value of [null, "0", "bad", "101", "200"])
    expect(zoomPercent(value)).toBe(100);
  expect(zoomPercent("115")).toBe(115);
});

test("text size changes the text and leaves every panel where it was", async ({
  page,
}) => {
  await mockDesktop(page);
  await page.goto("/");
  await page.getByRole("button", { name: "New agent", exact: true }).click();
  await page.getByRole("button", { name: "New Codex" }).click();
  const message = page.getByRole("textbox", { name: "Message", exact: true });
  await message.focus();
  const size = () =>
    message.evaluate((e) => parseFloat(getComputedStyle(e).fontSize));
  const panels = () =>
    page.evaluate(() =>
      [...document.querySelectorAll("aside, main")].map((e) => {
        const { left, width } = e.getBoundingClientRect();
        return [left, width];
      }),
    );
  const before = { size: await size(), panels: await panels() };
  expect(before.panels.length).toBeGreaterThan(1);
  for (let i = 0; i < 4; i++) await page.keyboard.press("Meta+=");
  await expect.poll(size).toBeCloseTo(before.size * 1.2, 1);
  expect(await panels()).toEqual(before.panels);
  await page.reload();
  await expect
    .poll(() => page.evaluate(() => localStorage.getItem("levity.windowZoom")))
    .toBe("120");
  await message.focus();
  await expect.poll(size).toBeCloseTo(before.size * 1.2, 1);
  await page.keyboard.press("Meta+0");
  await expect.poll(size).toBe(before.size);
  for (let i = 0; i < 3; i++) await page.keyboard.press("Meta+-");
  await expect.poll(size).toBeCloseTo(before.size * 0.85, 1);
  expect(await panels()).toEqual(before.panels);
});
