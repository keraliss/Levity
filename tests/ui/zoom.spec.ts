import { expect, test } from "@playwright/test";
import { calls, mockDesktop } from "./mock";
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
  expect(nextZoom(200, "in")).toBe(200);
  expect(nextZoom(75, "out")).toBe(75);
  expect(nextZoom(135, "reset")).toBe(100);
  for (const value of [null, "0", "bad", "101", "500"])
    expect(zoomPercent(value)).toBe(100);
  expect(zoomPercent("115")).toBe(115);
});
test("chat zoom reaches the native window and survives reload", async ({
  page,
}) => {
  await mockDesktop(page);
  await page.goto("/");
  await page.getByRole("button", { name: "New agent", exact: true }).click();
  await page.getByRole("button", { name: "New Codex" }).click();
  await page.getByRole("textbox", { name: "Message", exact: true }).focus();
  const value = async () =>
    (await calls(page, "plugin:webview|set_webview_zoom")).at(-1)?.args.value;
  await page.keyboard.press("Meta+=");
  await expect.poll(value).toBe(1.05);
  await expect
    .poll(() => page.evaluate(() => localStorage.getItem("levity.windowZoom")))
    .toBe("105");
  await page.reload();
  await expect.poll(value).toBe(1.05);
  await page.keyboard.press("Meta+-");
  await expect.poll(value).toBe(1);
  await page.keyboard.press("Meta+-");
  await expect.poll(value).toBe(0.95);
  await page.keyboard.press("Meta+0");
  await expect.poll(value).toBe(1);
});

test("the desktop API passes the zoom ratio to the current window", async () => {
  const { mockIPC, mockWindows, clearMocks } =
    await import("@tauri-apps/api/mocks");
  const { getCurrentWebview } = await import("@tauri-apps/api/webview");
  const previous = Object.getOwnPropertyDescriptor(globalThis, "window");
  Object.defineProperty(globalThis, "window", {
    value: {},
    configurable: true,
  });
  try {
    mockWindows("preview");
    const commands: unknown[] = [];
    mockIPC((command, args) => {
      commands.push([command, args]);
    });
    await getCurrentWebview().setZoom(nextZoom(100, "in") / 100);
    expect(commands).toEqual([
      ["plugin:webview|set_webview_zoom", { label: "preview", value: 1.05 }],
    ]);
  } finally {
    clearMocks();
    if (previous) Object.defineProperty(globalThis, "window", previous);
    else Reflect.deleteProperty(globalThis, "window");
  }
});
