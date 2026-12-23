import { useEffect, useMemo, useRef, useState } from "react";
import { Command, Search } from "lucide-react";
import { FileIcon } from "./EditorNavigation";
import { fuzzyFilter } from "./files";
import type { Entry } from "./ipc";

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

/** Find a file by name: type to filter, arrows to move, Enter to open. */
export function QuickOpen({
  files,
  searchShortcut,
  onOpen,
  onSearch,
  onClose,
}: {
  files: Entry[];
  searchShortcut: string;
  onOpen: (path: string) => void;
  onSearch: (query: string) => void;
  onClose: () => void;
}) {
  const [query, setQuery] = useState("");
  const [index, setIndex] = useState(0);
  const list = useRef<HTMLDivElement>(null);
  const matches = useMemo(
    () => fuzzyFilter(files, query.trim(), (f) => f.path, 80),
    [files, query],
  );
  const selected = Math.min(index, matches.length - 1);
  useEffect(() => {
    list.current
      ?.querySelector(".selected")
      ?.scrollIntoView({ block: "nearest" });
  }, [selected, matches]);
  return (
    <div className="modal-backdrop" onClick={onClose}>
      <section
        className="modal quick-modal"
        onClick={(e) => e.stopPropagation()}
      >
        <input
          autoFocus
          placeholder="Find a file…"
          aria-label="Find a file"
          value={query}
          onChange={(e) => {
            setQuery(e.target.value);
            setIndex(0);
          }}
          onKeyDown={(e) => {
            if (e.nativeEvent.isComposing) return;
            if (e.key === "Escape") {
              e.preventDefault();
              onClose();
            } else if (e.key === "ArrowDown" || e.key === "ArrowUp") {
              e.preventDefault();
              const step = e.key === "ArrowDown" ? 1 : -1;
              if (matches.length)
                setIndex((selected + step + matches.length) % matches.length);
            } else if (e.key === "Enter") {
              e.preventDefault();
              if (matches[selected]) onOpen(matches[selected].path);
            }
          }}
        />
        <button onClick={() => onSearch(query)}>
          <Search size={14} /> Search in files <kbd>{searchShortcut}</kbd>
        </button>
        <div ref={list}>
          {matches.map((f, i) => (
            <button
              key={f.path}
              className={i === selected ? "selected" : ""}
              aria-current={i === selected}
              onClick={() => onOpen(f.path)}
            >
              <FileIcon path={f.path} />
              {f.path}
            </button>
          ))}
        </div>
      </section>
    </div>
  );
}
