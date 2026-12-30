import { useEffect, useRef, useState } from "react";
import { File, ChevronRight, RefreshCw, Sparkles, X } from "lucide-react";
import { call } from "./ipc";

export type SearchMatch = {
  path: string;
  line: number;
  text: string;
  column: number;
  highlights: [number, number][];
};

type SearchResults = {
  matches: SearchMatch[];
  truncated: boolean;
};

type BoundResults = SearchResults & {
  query: string;
  projectPath: string;
  exact: boolean;
  limit: number;
};

export function SearchPanel({
  projectPath,
  query,
  setQuery,
  focus,
  onClose,
  onOpenFile,
  onAddToChat,
}: {
  projectPath: string;
  query: string;
  setQuery: (value: string) => void;
  focus: number;
  onClose: () => void;
  onOpenFile: (
    path: string,
    line: number,
    projectPath: string,
    column: number,
    matchLength: number,
  ) => void;
  onAddToChat: (text: string, projectPath: string) => void;
}) {
  const [selected, setSelected] = useState<SearchMatch | null>(null);
  const [revision, refresh] = useState(0);
  const [exact, setExact] = useState(false);
  const [limit, setLimit] = useState(500);
  const [bound, setBound] = useState<BoundResults | null>(null);
  const [searching, setSearching] = useState(false);
  const [error, setError] = useState("");
  const inputRef = useRef<HTMLInputElement>(null);

  useEffect(() => {
    if (focus) {
      inputRef.current?.focus();
      inputRef.current?.select();
    }
  }, [focus]);

  useEffect(() => {
    setSelected(null);
    setError("");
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
      call<SearchResults>("search_files", {
        query: q,
        exact,
        maxResults: limit,
        projectPath: reqProject,
      })
        .then((results) => {
          if (alive) {
            setBound({
              query: q,
              projectPath: reqProject,
              exact,
              limit,
              ...results,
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
  }, [query, projectPath, exact, limit, revision]);

  const trimmed = query.trim();
  const isFresh =
    !searching &&
    bound !== null &&
    bound.query === trimmed &&
    bound.exact === exact &&
    bound.limit === limit &&
    bound.projectPath === projectPath;
  const visibleMatches =
    bound && bound.projectPath === projectPath ? bound.matches : [];

  const groups = new Map<string, SearchMatch[]>();
  for (const match of visibleMatches) {
    const rows = groups.get(match.path);
    if (rows) rows.push(match);
    else groups.set(match.path, [match]);
  }
  function openMatch(match: SearchMatch, hit = 0) {
    if (!isFresh) return;
    setSelected(match);
    const [start, end] = match.highlights[hit] ?? [0, 0];
    const column = match.column + start - (match.highlights[0]?.[0] ?? 0);
    onOpenFile(match.path, match.line, projectPath, column, end - start);
  }

  return (
    <section
      hidden={!focus}
      className="project-search"
      aria-label="Search in files"
      onKeyDown={(e) => {
        if (e.key === "Escape") {
          e.preventDefault();
          onClose();
        }
      }}
    >
      <div className="search-field">
        <input
          ref={inputRef}
          placeholder="Search in files"
          aria-label="Search file contents"
          value={query}
          onChange={(e) => {
            setQuery(e.target.value);
            setLimit(500);
          }}
          onKeyDown={(e) => {
            const first = visibleMatches[0];
            if (
              e.key === "Enter" &&
              isFresh &&
              first &&
              !e.nativeEvent.isComposing
            ) {
              e.preventDefault();
              openMatch(first);
            }
          }}
        />
        {query && (
          <button
            title="Clear search"
            onClick={() => {
              setQuery("");
              setLimit(500);
              inputRef.current?.focus();
            }}
          >
            <X size={13} />
          </button>
        )}
      </div>
      <div className="search-tools">
        <button
          className="search-exact"
          aria-pressed={exact}
          title="Match the whole word with the same capitalization"
          onClick={() => {
            setExact(!exact);
            setLimit(500);
            inputRef.current?.focus();
          }}
        >
          Exact word
        </button>
        {visibleMatches.length > 0 && (
          <button
            className="draft-ai-btn"
            disabled={!isFresh}
            title={
              isFresh
                ? "Add these matches to your message"
                : "Waiting for search results to update…"
            }
            onClick={() => {
              if (!isFresh || !bound) return;
              const summary = bound.matches
                .slice(0, 25)
                .map((r) => `- \`${r.path}:${r.line}\`: ${r.text}`)
                .join("\n");
              onAddToChat(
                `Search results for \`${bound.query}\`:\n${summary}\n\n`,
                bound.projectPath,
              );
            }}
          >
            <Sparkles size={11} />
            Add to chat
          </button>
        )}
        <button
          title="Refresh search"
          disabled={!trimmed || searching}
          onClick={() => refresh((n) => n + 1)}
        >
          <RefreshCw size={12} />
        </button>
      </div>
      <div className="search-summary" role="status">
        {isFresh &&
          bound &&
          visibleMatches.length > 0 &&
          `${visibleMatches.length}${bound.truncated ? "+" : ""} matching ${visibleMatches.length === 1 ? "line" : "lines"} in ${groups.size} ${groups.size === 1 ? "file" : "files"}`}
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
            Search saved project files up to 1 MB. Hidden and ignored files are
            skipped.
          </div>
        )}
        {Array.from(groups, ([path, rows]) => {
          const split = path.lastIndexOf("/");
          return (
            <details
              open
              key={JSON.stringify([bound?.query, path])}
              title={path}
            >
              <summary>
                <ChevronRight size={12} />
                <File size={12} />
                <strong>{path.slice(split + 1)}</strong>
                <span>{path.slice(0, Math.max(0, split))}</span>
                <small>{rows.length}</small>
              </summary>
              {rows.map((r) => (
                <button
                  key={r.line}
                  className="search-row"
                  disabled={!isFresh}
                  title={`${path}:${r.line}  ${r.text}`}
                  aria-current={selected === r}
                  onClick={(event) =>
                    openMatch(
                      r,
                      event.target instanceof HTMLElement
                        ? Number(event.target.dataset.hit ?? 0)
                        : 0,
                    )
                  }
                >
                  <span className="search-line">{r.line}</span>
                  <code className="search-snippet">
                    {r.highlights.flatMap(([start, end], j) => [
                      r.text.slice(j ? r.highlights[j - 1][1] : 0, start),
                      <mark key={start} data-hit={j}>
                        {r.text.slice(start, end)}
                      </mark>,
                    ])}
                    {r.text.slice(r.highlights.at(-1)?.[1] ?? 0)}
                  </code>
                </button>
              ))}
            </details>
          );
        })}
        {isFresh &&
          bound?.truncated &&
          (limit < 5000 && visibleMatches.length === limit ? (
            <button onClick={() => setLimit(Math.min(limit * 2, 5000))}>
              Show more results
            </button>
          ) : (
            <div className="palette-empty">
              Search limit reached. Try a more specific term.
            </div>
          ))}
      </div>
    </section>
  );
}
