import { useState } from "react";
import { agents, displayValue, exactValue, type Metric } from "./usageMetrics";

type Slice = {
  name: string;
  label: string;
  value: number | null;
  share: number | null;
};
const palette = ["var(--accent)", "#6eafaa", "#a594db", "#db8395", "#739ede"];
function color(i: number, agent?: string) {
  const id =
    agent && Object.entries(agents).find(([, name]) => name === agent)?.[0];
  return id
    ? "var(--dot-" + id + ")"
    : (palette[i] ?? `hsl(${(137 * i) % 360} 45% 60%)`);
}
function percent(n: number) {
  return (
    (n > 0 && n < 1 ? "<1" : n > 99 && n < 100 ? ">99" : Math.round(n)) + "%"
  );
}

export function UsageRing({
  items,
  metric,
  title,
}: {
  items: Slice[];
  metric: Metric;
  title: string;
}) {
  const [active, setActive] = useState<string>();
  const selected = items.find((r) => r.name === active) ?? items[0];
  const paint = (i: number) =>
    color(i, title === "Agents" ? items[i].name : undefined);
  let offset = 0;
  return (
    <>
      {items.some((r) => r.share != null && r.share > 0) && (
        <div
          className="usage-ring"
          role="img"
          aria-label={
            title +
            " by " +
            metric +
            " · " +
            selected.label +
            " " +
            (selected.share == null ? "unavailable" : percent(selected.share))
          }
        >
          <svg viewBox="0 0 120 120" aria-hidden="true">
            {items.map(({ name, share }, i) => {
              if (!share || share < 0) return null;
              const start = offset;
              offset += share;
              const gap = share === 100 ? 0 : Math.min(0.65, share / 5);
              return (
                <circle
                  key={name}
                  cx="60"
                  cy="60"
                  r="51"
                  pathLength="100"
                  fill="none"
                  stroke={paint(i)}
                  strokeWidth={name === selected.name ? 13 : 10}
                  strokeDasharray={`${share - gap} ${100 - share + gap}`}
                  strokeDashoffset={-start - gap / 2}
                  transform="rotate(-90 60 60)"
                />
              );
            })}
          </svg>
          <div>
            <b>{selected.share == null ? "—" : percent(selected.share)}</b>
            <span>{selected.label}</span>
          </div>
        </div>
      )}
      <div className="usage-legend" onMouseLeave={() => setActive(undefined)}>
        {items.map(({ name, label, value, share }, i) => (
          <div
            key={name}
            className="insight-item usage-line"
            title={name}
            tabIndex={0}
            onMouseEnter={() => setActive(name)}
            onFocus={() => setActive(name)}
            onBlur={() => setActive(undefined)}
          >
            <i style={{ background: paint(i) }} />
            <span>{label}</span>
            <b title={exactValue(value, metric)}>
              {displayValue(value, metric)}
            </b>
            <small>{share == null ? "—" : percent(share)}</small>
          </div>
        ))}
      </div>
    </>
  );
}
