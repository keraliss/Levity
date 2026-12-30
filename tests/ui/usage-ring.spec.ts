import { expect, test } from "@playwright/test";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { UsageRing } from "../../ui/UsageRing";

function draw(shares: (number | null)[]) {
  return renderToStaticMarkup(
    createElement(UsageRing, {
      title: "Agents",
      metric: "Tokens",
      items: shares.map((share, i) => ({
        name: ["Claude", "Codex", "Gemini"][i],
        label: ["Claude", "Codex", "Gemini"][i],
        value: share == null ? null : share * 10,
        share,
      })),
    }),
  );
}
test("shares use agent colors and preserve small slices", () => {
  const html = draw([56, 43.9, 0.1]);
  expect(html.match(/<circle/g)).toHaveLength(3);
  expect(html).toContain("Agents by Tokens · Claude 56%");
  expect(html).toContain("var(--dot-agy)");
  expect(html).toContain("&lt;1%");
  expect(html).not.toMatch(/NaN|Infinity/);
});
test("missing counts have no invented slices", () => {
  expect(draw([null, null])).not.toContain("<svg");
  expect(draw([100, null]).match(/<circle/g)).toHaveLength(1);
  expect(draw([100, null])).toContain("100%");
});
