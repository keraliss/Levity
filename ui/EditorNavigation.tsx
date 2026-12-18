import { useState, useEffect, useRef } from "react";
import {
  Braces,
  File,
  FileCode2,
  FileText,
  FileCog,
  FileImage,
  Terminal,
  ListTree,
  Folder,
} from "lucide-react";
import type { EditorView } from "@codemirror/view";
import { call, type Entry } from "./ipc";

const fileTypes: [RegExp, typeof File, string][] = [
  [/^(sh|bash|zsh|fish|ps1|bashrc|zshrc)$/, Terminal, "#83c99b"],
  [/^(md|markdown|txt|rst)$/, FileText, "#92bfff"],
  [/^(json|jsonc)$/, Braces, "#eabd63"],
  [/^(ini|toml|env|lock|yaml|yml|conf)$/, FileCog, "#b99ae5"],
  [/^(png|gif|webp|svg|jpg|jpeg)$/, FileImage, "#e992bc"],
  [/^(ts|tsx|go|py|c|cpp|h)$/, FileCode2, "#63bfea"],
  [/^(js|jsx|mjs)$/, FileCode2, "#eaca59"],
  [/^(rs|html|java|swift)$/, FileCode2, "#ee9569"],
  [/^(css|scss|rb|php|sql)$/, FileCode2, "#c99bf1"],
];
export function FileIcon({ path, size = 14 }: { path: string; size?: number }) {
  const ext = path.toLowerCase().split(".").pop()!;
  const type = fileTypes.find(([pattern]) => pattern.test(ext));
  const Icon = type?.[1] ?? File;
  return (
    <Icon
      size={size}
      style={{
        color: type?.[2] ?? "var(--text-muted)",
        opacity: 1,
        flexShrink: 0,
      }}
    />
  );
}

function outline(view: EditorView) {
  const items: { line: number; name: string }[] = [];
  const doc = view.state.doc;
  for (let i = 1; i <= doc.lines; i++) {
    const line = doc.line(i).text;
    const name =
      line.match(/^\s*#{1,6}\s+(.+)/)?.[1] ??
      line.match(
        /^\s*(?:(?:export|default|declare|pub(?:\([^)]*\))?|public|protected|private|static|abstract|async|unsafe|final|open)\s+)*(?:class|struct|enum|trait|impl|interface|type|fn|def|func|function|module|const|let|var|namespace|record)\s+\*?([\w$.:]+)/,
      )?.[1] ??
      line.match(
        /^\s*(?!if\b|for\b|while\b|switch\b|catch\b|return\b)(?:[\w<>*]+\s+)*([\w$]+)\s*\([^;]*\)\s*(?::[^{}]+)?\s*\{/,
      )?.[1];
    if (name) items.push({ name, line: i });
  }
  return items;
}

export function EditorNavigation({
  path,
  projectPath,
  onOpen,
  view,
  onJump,
}: {
  path: string;
  projectPath?: string;
  onOpen: (path: string) => void;
  view: () => EditorView | null;
  onJump: (line: number) => void;
}) {
  const [dir, setDir] = useState<string | null>(null);
  const [entries, setEntries] = useState<Entry[]>([]);
  const [symbols, setSymbols] = useState<ReturnType<typeof outline> | null>(
    null,
  );
  const [message, setMessage] = useState("");
  const ref = useRef<HTMLDivElement>(null);
  const parts = path.split("/");
  const crumbs = useRef<HTMLSpanElement>(null);
  useEffect(() => {
    const el = crumbs.current;
    if (!el) return;
    const observer = new ResizeObserver(() => {
      el.scrollLeft = el.scrollWidth;
    });
    observer.observe(el);
    return () => observer.disconnect();
  }, [path]);
  const close = () => {
    setDir(null);
    setSymbols(null);
  };
  useEffect(() => {
    if (dir === null && !symbols) return;
    const outside = (e: PointerEvent) => {
      if (!ref.current?.contains(e.target as Node)) close();
    };
    const escape = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        e.preventDefault();
        close();
      }
    };
    document.addEventListener("pointerdown", outside);
    document.addEventListener("keydown", escape);
    return () => {
      document.removeEventListener("pointerdown", outside);
      document.removeEventListener("keydown", escape);
    };
  }, [dir, symbols]);
  useEffect(() => {
    if (dir === null) return;
    let alive = true;
    setEntries([]);
    setMessage("Loading…");
    call<Entry[]>("list_files", { path: dir, projectPath }).then(
      (rows) => {
        if (alive) {
          setEntries(rows);
          setMessage(rows.length ? "" : "Empty folder");
        }
      },
      (e) => {
        if (alive) setMessage(String(e));
      },
    );
    return () => {
      alive = false;
    };
  }, [dir, projectPath]);
  return (
    <div className="editor-nav" ref={ref}>
      <button
        title="File outline"
        aria-expanded={!!symbols}
        onClick={() => {
          const v = view();
          setDir(null);
          setSymbols(symbols ? null : v ? outline(v) : []);
        }}
      >
        <ListTree size={15} />
      </button>
      <span className="editor-path" ref={crumbs} title={path}>
        {parts.map((name, i) => (
          <button
            key={i}
            title={i === parts.length - 1 ? "Browse sibling files" : name}
            onClick={() => {
              setSymbols(null);
              const target = parts
                .slice(0, Math.min(i + 1, parts.length - 1))
                .join("/");
              setDir(dir === target ? null : target);
            }}
          >
            {i > 0 && "/"}
            {name}
          </button>
        ))}
      </span>
      {(symbols || dir !== null) && (
        <div className="editor-menu">
          {symbols &&
            (symbols.length
              ? symbols.map((s) => (
                  <button
                    key={s.line}
                    onClick={() => {
                      close();
                      onJump(s.line);
                    }}
                  >
                    {s.name}
                    <small>{s.line}</small>
                  </button>
                ))
              : "No symbols found")}
          {dir !== null && (
            <>
              {dir && (
                <button
                  onClick={() => setDir(dir.split("/").slice(0, -1).join("/"))}
                >
                  ↑ {dir}
                </button>
              )}
              {message}
              {entries.map((e) => (
                <button
                  key={e.path}
                  onClick={() => {
                    if (e.directory) setDir(e.path);
                    else {
                      close();
                      onOpen(e.path);
                    }
                  }}
                >
                  {e.directory ? (
                    <Folder size={14} />
                  ) : (
                    <FileIcon path={e.path} />
                  )}
                  {e.name}
                </button>
              ))}
            </>
          )}
        </div>
      )}
    </div>
  );
}
