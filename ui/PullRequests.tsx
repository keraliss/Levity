import { useCallback, useEffect, useRef, useState } from "react";
import { ChevronRight, ExternalLink } from "lucide-react";
import { openUrl } from "./chatApi";
import { Markdown } from "./chat/markdown";
import { call } from "./ipc";
import "./pull-requests.css";

export type PullRequest = {
  number: number;
  title: string;
  url: string;
  body: string;
  isDraft: boolean;
  mergeable: "MERGEABLE" | "CONFLICTING" | "UNKNOWN";
  headRefName: string;
  baseRefName: string;
  additions: number;
  deletions: number;
  updatedAt: string;
  isCrossRepository: boolean;
  author: { login: string } | null;
  files: { path: string; additions: number; deletions: number }[];
  checks: { total: number; failed: string[]; running: string[] };
};
type Overview = {
  unavailable: string | null;
  canMerge: boolean;
  prs: PullRequest[];
};
export type PullRequestList = {
  data: Overview | null;
  error: string;
  loading: boolean;
  reload: () => void;
};

/** The open pull requests of a project, kept up to date while the window is in use. */
export function usePullRequests(path: string | undefined): PullRequestList {
  const [state, setState] = useState<{
    path?: string;
    data: Overview | null;
    error: string;
  }>({ data: null, error: "" });
  const [loading, setLoading] = useState(false);
  const wanted = useRef(path);
  wanted.current = path;
  const run = useRef(0);
  const reload = useCallback(() => {
    if (!path) return;
    const id = ++run.current;
    const current = () => run.current === id && wanted.current === path;
    setLoading(true);
    call<Overview>("pr_list", { projectPath: path })
      .then((data) => current() && setState({ path, data, error: "" }))
      // Offline for a moment: what was there is still the best answer.
      .catch(
        (e) =>
          current() &&
          setState((old) => ({
            path,
            data: old.path === path ? old.data : null,
            error: String(e instanceof Error ? e.message : e),
          })),
      )
      .finally(() => current() && setLoading(false));
  }, [path]);
  useEffect(reload, [reload]);
  const mine = state.path === path;
  const waiting =
    mine &&
    state.data?.prs.some(
      (pr) => pr.checks.running.length > 0 || pr.mergeable === "UNKNOWN",
    );
  useEffect(() => {
    if (!path) return;
    const poll = () => {
      if (!document.hidden) reload();
    };
    const timer = setInterval(poll, waiting ? 20_000 : 60_000);
    window.addEventListener("focus", poll);
    return () => {
      clearInterval(timer);
      window.removeEventListener("focus", poll);
    };
  }, [path, reload, waiting]);
  return {
    data: mine ? state.data : null,
    error: mine ? state.error : "",
    loading,
    reload,
  };
}

const count = (n: number, one: string) => `${n} ${one}${n === 1 ? "" : "s"}`;

export function statusOf(pr: PullRequest): {
  tone: "ready" | "wait" | "bad" | "draft";
  text: string;
} {
  if (pr.mergeable === "CONFLICTING")
    return { tone: "bad", text: `Conflicts with ${pr.baseRefName}` };
  if (pr.checks.failed.length)
    return {
      tone: "bad",
      text: `${count(pr.checks.failed.length, "check")} failed`,
    };
  if (pr.isDraft) return { tone: "draft", text: "Draft" };
  if (pr.checks.running.length)
    return {
      tone: "wait",
      text: `${count(pr.checks.running.length, "check")} still running`,
    };
  if (pr.mergeable !== "MERGEABLE")
    return { tone: "wait", text: "GitHub is looking for conflicts" };
  return {
    tone: "ready",
    text: pr.checks.total ? "Ready to merge" : "Ready to merge, has no checks",
  };
}

/**
 * The one thing an agent can do for a pull request in its current state. The
 * title stays out of the request: it is sent as is, and others can write titles.
 */
export function agentJob(pr: PullRequest, here: boolean) {
  const name = `pull request #${pr.number}`;
  const place = `Push the fix to its branch ${pr.headRefName}, not to a new pull request.${
    here
      ? ""
      : " This folder is on another branch: work in a separate git worktree, so that this folder and other agents keep theirs."
  }`;
  // Only its author can push to the branch of a fork.
  if (!pr.isCrossRepository && pr.mergeable === "CONFLICTING")
    return {
      label: "Fix conflicts",
      hint: "An agent resolves the conflicts and updates the pull request",
      text: `Resolve the conflicts of ${name} with ${pr.baseRefName}. Keep what both sides intended, and run the tests. ${place}`,
    };
  if (!pr.isCrossRepository && pr.checks.failed.length)
    return {
      label: "Fix checks",
      hint: "An agent finds out why the checks fail and updates the pull request",
      text: `Fix the failing checks of ${name}: ${pr.checks.failed.join(", ")}. Read their logs first. ${place}`,
    };
  return {
    label: "Review",
    hint: "An agent reads the changes and tells you if they are safe to merge",
    text: `Review ${name}. Look for bugs, missing tests and anything that differs from its description. Do not change, comment on or merge anything. Say first whether it is safe to merge and why, then list the problems, the most important first.`,
  };
}

export function PullRequests({
  list,
  branch,
  busy,
  confirm,
  onAsk,
  onSwitch,
  onMerge,
  onError,
}: {
  list: PullRequestList;
  /** The branch of the open folder. */
  branch: string;
  busy: boolean;
  confirm: (title: string, message: string, label?: string) => Promise<boolean>;
  /** Starts a session with this request. */
  onAsk: (text: string) => void;
  onSwitch: (branch: string) => void;
  onMerge: (pr: PullRequest, ignoreChecks: boolean) => Promise<void>;
  onError: (error: string) => void;
}) {
  const [open, setOpen] = useState<number | null>(null);
  const [merging, setMerging] = useState<number | null>(null);
  const { data, error } = list;
  const prs = data?.prs ?? [];
  const authors = new Set(prs.map((pr) => pr.author?.login));

  const merge = async (pr: PullRequest) => {
    const unfinished = [...pr.checks.failed, ...pr.checks.running];
    const ok = await confirm(
      `Merge #${pr.number} into ${pr.baseRefName}?`,
      `"${pr.title}" changes ${count(pr.files.length, "file")} and goes into ${pr.baseRefName} on GitHub.${
        unfinished.length
          ? ` Not all checks passed: ${unfinished.join(", ")}.`
          : ""
      }`,
      unfinished.length ? "Merge anyway" : "Merge",
    );
    if (!ok) return;
    setMerging(pr.number);
    try {
      await onMerge(pr, unfinished.length > 0);
    } finally {
      setMerging(null);
    }
  };

  if (!data || data.unavailable || !prs.length)
    return (
      <div className="pr-empty" role="status">
        {data?.unavailable
          ? `Pull requests cannot be shown: ${data.unavailable}.`
          : error
            ? `GitHub could not be reached: ${error}`
            : data
              ? "No open pull requests."
              : "Loading pull requests…"}
      </div>
    );
  return (
    <div className="pr-list">
      {error && (
        <div className="pr-stale" role="status" title={error}>
          GitHub could not be reached. This list may be out of date.
        </div>
      )}
      {prs.map((pr) => {
        const status = statusOf(pr);
        const expanded = open === pr.number;
        const here = pr.headRefName === branch && !pr.isCrossRepository;
        const job = agentJob(pr, here);
        const blocked = pr.isDraft
          ? "It is a draft. Mark it as ready on GitHub first."
          : pr.mergeable === "CONFLICTING"
            ? "Its conflicts have to be resolved first."
            : !data.canMerge
              ? "You cannot merge in this repository."
              : "";
        return (
          <article
            key={pr.number}
            className="pr-card"
            aria-label={`Pull request ${pr.number}`}
          >
            <div className="pr-top">
              <button
                className="pr-head"
                aria-expanded={expanded}
                onClick={() => setOpen(expanded ? null : pr.number)}
              >
                <ChevronRight size={13} />
                <span className="pr-title">
                  {pr.title} <span className="pr-number">#{pr.number}</span>
                </span>
              </button>
              <button
                className="pr-open"
                title="Open on GitHub"
                aria-label={`Open pull request ${pr.number} on GitHub`}
                onClick={() =>
                  void openUrl(pr.url).catch((e) => onError(String(e)))
                }
              >
                <ExternalLink size={12} />
              </button>
            </div>{" "}
            <div className="pr-facts">
              <span className={`pr-status ${status.tone}`}>{status.text}</span>
              <span>
                {count(pr.files.length, "file")}{" "}
                <span className="pr-added">+{pr.additions}</span>{" "}
                <span className="pr-removed">−{pr.deletions}</span>
              </span>
              {here && <span className="pr-here">In this folder</span>}
              {authors.size > 1 && pr.author && <span>{pr.author.login}</span>}
            </div>
            {expanded && (
              <div className="pr-details">
                {[...pr.checks.failed, ...pr.checks.running].map((check) => (
                  <div className="pr-check" key={check}>
                    {check}
                  </div>
                ))}
                {pr.body.trim() ? (
                  <Markdown text={pr.body} />
                ) : (
                  <p>No description.</p>
                )}
                <ul aria-label="Changed files">
                  {pr.files.map((file) => (
                    <li key={file.path}>
                      <span title={file.path}>{file.path}</span>
                      <span className="pr-added">+{file.additions}</span>
                      <span className="pr-removed">−{file.deletions}</span>
                    </li>
                  ))}
                </ul>
              </div>
            )}
            <div className="pr-actions">
              <button
                className={`pr-merge ${status.tone}`}
                disabled={busy || merging !== null || !!blocked}
                title={blocked || `Merge into ${pr.baseRefName} on GitHub`}
                onClick={() => void merge(pr)}
              >
                {merging === pr.number ? "Merging…" : "Merge"}
              </button>
              <button title={job.hint} onClick={() => onAsk(job.text)}>
                {job.label}
              </button>
              {!here && !pr.isCrossRepository && (
                <button
                  disabled={busy}
                  title={`Switch this folder to ${pr.headRefName}`}
                  onClick={() => onSwitch(pr.headRefName)}
                >
                  Switch
                </button>
              )}
            </div>
          </article>
        );
      })}
    </div>
  );
}
