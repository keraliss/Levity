import { useEffect, useRef, useState } from "react";
import { File, Search, Sparkles, X } from "lucide-react";
import { call } from "./ipc";

export type SearchMatch = {
  path: string;
  line: number;
  text: string;
};

type BoundResults = {
  query: string;
  projectPath: string;
  matches: SearchMatch[];
};

export function SearchModal({
  projectPath,
  onClose,
  onOpenFile,
  onAskAi,
}: {
  projectPath: string;
  onClose: () => void;
  onOpenFile: (path: string, line: number, projectPath: string) => void;
  onAskAi: (prompt: string, projectPath: string) => void;
}) {
  const [query, setQuery] = useState("");
  const [bound, setBound] = useState<BoundResults | null>(null);
  const [searching, setSearching] = useState(false);
  const [error, setError] = useState("");
  const inputRef = useRef<HTMLInputElement>(null);

  useEffect(() => {
    inputRef.current?.focus();
    return () => {
      void call("cancel_search").catch(() => {});
    };
  }, []);

  useEffect(() => {
    const q = query.trim();
    if (!q) {
      setBound(null);
      setError("");
      setSearching(false);
      void call("cancel_search").catch(() => {});
      return;
    }
    let alive = true;
    const reqProject = projectPath;
    const timer = window.setTimeout(() => {
      setSearching(true);
      setError("");
      call<SearchMatch[]>("search_files", {
        query: q,
        maxResults: 150,
        projectPath: reqProject,
      })
        .then((list) => {
          if (alive) {
            setBound({
              query: q,
              projectPath: reqProject,
              matches: Array.isArray(list) ? list : [],
            });
          }
        })
        .catch((e) => {
          if (alive) {
            setBound(null);
            setError(String(e instanceof Error ? e.message : e));
          }
        })
        .finally(() => {
          if (alive) setSearching(false);
        });
    }, 180);
    return () => {
      alive = false;
      window.clearTimeout(timer);
      void call("cancel_search").catch(() => {});
    };
  }, [query, projectPath]);

  const trimmed = query.trim();
  const isFresh =
    !searching &&
    bound !== null &&
    bound.query === trimmed &&
    bound.projectPath === projectPath;
  const visibleMatches =
    bound && bound.projectPath === projectPath ? bound.matches : [];

  return (
    <div className="modal-backdrop" onClick={onClose}>
      <section
        className="modal search-modal"
        role="dialog"
        aria-label="Search in files"
        onClick={(e) => e.stopPropagation()}
      >
        <div className="palette-input-row">
          <Search size={15} className="palette-search-icon" />
          <input
            ref={inputRef}
            placeholder="Search text across project files…"
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === "Escape") {
                e.preventDefault();
                onClose();
              }
            }}
          />
          {visibleMatches.length > 0 && (
            <button
              className="draft-ai-btn"
              disabled={!isFresh}
              title={
                isFresh
                  ? "Send these search matches to the active agent"
                  : "Waiting for search results to update…"
              }
              onClick={() => {
                if (!isFresh || !bound) return;
                const summary = bound.matches
                  .slice(0, 25)
                  .map((r) => `- \`${r.path}:${r.line}\`: ${r.text}`)
                  .join("\n");
                onClose();
                onAskAi(
                  `Search results for \`${bound.query}\`:\n${summary}\n\n`,
                  bound.projectPath,
                );
              }}
            >
              <Sparkles size={11} />
              Ask AI
            </button>
          )}
          <button title="Close search" onClick={onClose}>
            <X size={15} />
          </button>
        </div>
        <div className="search-results">
          {error && <div className="viewer-message error">{error}</div>}
          {!error && (searching || (trimmed && !isFresh)) && (
            <div className="palette-empty">Searching…</div>
          )}
          {!error && isFresh && trimmed && visibleMatches.length === 0 && (
            <div className="palette-empty">No matches found</div>
          )}
          {!error && !trimmed && (
            <div className="palette-empty">
              Type to search across all non-ignored files (ripgrep-backed).
            </div>
          )}
          {visibleMatches.map((r, i) => (
            <button
              key={`${r.path}:${r.line}:${i}`}
              className="search-row"
              disabled={!isFresh}
              onClick={() => {
                if (!isFresh || !bound) return;
                onClose();
                onOpenFile(r.path, r.line, bound.projectPath);
              }}
            >
              <span className="search-row-head">
                <File size={12} />
                <span className="search-path">{r.path}</span>
                <span className="search-line">:{r.line}</span>
              </span>
              <code className="search-snippet">{r.text}</code>
            </button>
          ))}
        </div>
      </section>
    </div>
  );
}
