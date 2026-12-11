import { useEffect, useMemo, useRef, useState } from "react";
import { Command, Search } from "lucide-react";

export type PaletteAction = {
  id: string;
  label: string;
  category: "Agent" | "Editor" | "Git" | "View" | "Workspace";
  shortcut?: string;
  run: () => void;
};

export function CommandPalette({
  actions,
  onClose,
}: {
  actions: PaletteAction[];
  onClose: () => void;
}) {
  const [query, setQuery] = useState("");
  const [index, setIndex] = useState(0);
  const inputRef = useRef<HTMLInputElement>(null);

  useEffect(() => {
    inputRef.current?.focus();
  }, []);

  const filtered = useMemo(() => {
    const q = query.trim().toLowerCase();
    if (!q) return actions;
    return actions.filter(
      (a) =>
        a.label.toLowerCase().includes(q) ||
        a.category.toLowerCase().includes(q),
    );
  }, [actions, query]);

  useEffect(() => {
    setIndex(0);
  }, [query]);

  const execute = (action?: PaletteAction) => {
    if (!action) return;
    onClose();
    action.run();
  };

  return (
    <div className="modal-backdrop" onClick={onClose}>
      <section
        className="modal palette-modal"
        role="dialog"
        aria-label="Command palette"
        onClick={(e) => e.stopPropagation()}
      >
        <div className="palette-input-row">
          <Search size={15} className="palette-search-icon" />
          <input
            ref={inputRef}
            placeholder="Type a command or search actions…"
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === "Escape") {
                e.preventDefault();
                onClose();
              } else if (e.key === "ArrowDown") {
                e.preventDefault();
                setIndex((i) =>
                  filtered.length ? (i + 1) % filtered.length : 0,
                );
              } else if (e.key === "ArrowUp") {
                e.preventDefault();
                setIndex((i) =>
                  filtered.length
                    ? (i - 1 + filtered.length) % filtered.length
                    : 0,
                );
              } else if (e.key === "Enter") {
                e.preventDefault();
                execute(filtered[index]);
              }
            }}
          />
          <kbd>ESC</kbd>
        </div>
        <div className="palette-list">
          {filtered.length === 0 ? (
            <div className="palette-empty">No matching commands</div>
          ) : (
            filtered.map((a, i) => (
              <button
                key={a.id}
                className={`palette-item ${i === index ? "selected" : ""}`}
                onMouseEnter={() => setIndex(i)}
                onClick={() => execute(a)}
              >
                <span className="palette-cat">{a.category}</span>
                <span className="palette-label">{a.label}</span>
                {a.shortcut && <kbd>{a.shortcut}</kbd>}
              </button>
            ))
          )}
        </div>
        <div className="palette-footer">
          <Command size={11} />
          <span>↑↓ navigate · ↵ run · Esc close</span>
        </div>
      </section>
    </div>
  );
}
