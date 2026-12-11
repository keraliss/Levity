import { useEffect, useRef, useState, type ReactNode } from "react";

export type MenuItem = {
  key: string;
  label: string;
  detail?: string;
  icon?: ReactNode;
};

/** Autocomplete list above the composer (@-files and /commands). */
export function ComposerMenu({
  title,
  items,
  index,
  empty,
  onPick,
  onHover,
}: {
  title: string;
  items: MenuItem[];
  index: number;
  empty: string;
  onPick: (item: MenuItem) => void;
  onHover: (index: number) => void;
}) {
  const list = useRef<HTMLDivElement>(null);
  useEffect(() => {
    list.current
      ?.querySelector<HTMLElement>(`[data-index="${index}"]`)
      ?.scrollIntoView({ block: "nearest" });
  }, [index]);
  return (
    <div className="composer-menu" role="listbox" aria-label={title}>
      <div className="composer-menu-title">{title}</div>
      <div className="composer-menu-list" ref={list}>
        {items.length ? (
          items.map((item, i) => (
            <button
              type="button"
              role="option"
              aria-selected={i === index}
              data-index={i}
              key={item.key}
              className={i === index ? "active" : ""}
              // Keep focus (and the caret) in the textarea.
              onMouseDown={(e) => e.preventDefault()}
              onMouseMove={() => i !== index && onHover(i)}
              onClick={() => onPick(item)}
            >
              {item.icon}
              <span className="composer-menu-label">{item.label}</span>
              {item.detail && (
                <span className="composer-menu-detail">{item.detail}</span>
              )}
            </button>
          ))
        ) : (
          <div className="composer-menu-empty">{empty}</div>
        )}
      </div>
    </div>
  );
}

const trim = (n: number) => n.toFixed(1).replace(/\.0$/, "");
export const formatTokens = (n: number) =>
  n >= 1_000_000
    ? `${trim(n / 1_000_000)}M`
    : n >= 1000
      ? `${trim(n / 1000)}k`
      : String(n);

/** Ring showing how full the model's context window is. */
export function ContextMeter({
  tokens,
  limit,
  onCompact,
}: {
  tokens: number;
  limit: number;
  onCompact?: () => void;
}) {
  const [open, setOpen] = useState(false);
  const root = useRef<HTMLSpanElement>(null);
  useEffect(() => {
    if (!open) return;
    const away = (e: MouseEvent) => {
      if (!root.current?.contains(e.target as Node)) setOpen(false);
    };
    document.addEventListener("mousedown", away);
    return () => document.removeEventListener("mousedown", away);
  }, [open]);
  const ratio = Math.max(0, Math.min(1, tokens / limit));
  const r = 6;
  const circumference = 2 * Math.PI * r;
  const label = `${formatTokens(tokens)} / ${formatTokens(limit)} tokens`;
  const level = ratio > 0.9 ? "full" : ratio > 0.75 ? "amber" : "";
  return (
    <span className="context-meter-wrap" ref={root}>
      <button
        type="button"
        className={`context-meter ${level}`}
        title={label}
        aria-label={`Context ${Math.round(ratio * 100)}%: ${label}`}
        onClick={() => setOpen(!open)}
      >
        <svg width="16" height="16" viewBox="0 0 16 16" aria-hidden="true">
          <circle className="context-track" cx="8" cy="8" r={r} />
          <circle
            className="context-fill"
            cx="8"
            cy="8"
            r={r}
            strokeDasharray={`${circumference * ratio} ${circumference}`}
            transform="rotate(-90 8 8)"
          />
        </svg>
        <span className="context-percent">{Math.round(ratio * 100)}%</span>
      </button>
      {open && (
        <div className="context-pop" role="dialog" aria-label="Context usage">
          <div className="context-pop-line">
            <b>{Math.round(ratio * 100)}%</b> of the context window used
          </div>
          <div className="context-pop-sub">{label}</div>
          {onCompact && (
            <button
              type="button"
              className="context-compact"
              onClick={() => {
                setOpen(false);
                onCompact();
              }}
            >
              Compact conversation
            </button>
          )}
        </div>
      )}
    </span>
  );
}
