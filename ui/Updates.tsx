import { useCallback, useEffect, useRef, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import { Download, TriangleAlert, X } from "lucide-react";
import { openUrl } from "./chatApi";
import { call, desktop } from "./ipc";
import { loadChoices, notesSince, saveChoices } from "./releaseNotes";

const RELEASES = "https://github.com/keraliss/Levity/releases/latest";
const EVERY = 6 * 60 * 60 * 1000;

type Found = {
  version: string;
  current: string;
  notes: string;
  /** Why this copy of the app cannot replace itself. */
  blocked: string | null;
};
type Progress = { received: number; total: number | null };

const errorText = (e: unknown) => String(e instanceof Error ? e.message : e);

/** Looks for new versions. Nothing is downloaded before the user asks for it. */
export function useUpdates() {
  const [choices, setChoices] = useState(loadChoices);
  const [found, setFound] = useState<Found | null>(null);
  const [open, setOpen] = useState(false);
  const [checking, setChecking] = useState(false);
  /** The answer to a check the user asked for. */
  const [answer, setAnswer] = useState("");
  useEffect(() => saveChoices(choices), [choices]);
  const look = useCallback(async (asked: boolean) => {
    if (!desktop) return;
    if (asked) {
      setChecking(true);
      setAnswer("");
    }
    try {
      const next = await call<Found | null>("update_check");
      setFound(next);
      if (asked && next) setOpen(true);
      if (asked && !next) setAnswer("You have the newest version.");
    } catch (e) {
      // Being offline is no news when nobody asked.
      if (asked) setAnswer(errorText(e));
    } finally {
      if (asked) setChecking(false);
    }
  }, []);
  useEffect(() => {
    if (!choices.look) return;
    void look(false);
    const timer = setInterval(() => void look(false), EVERY);
    return () => clearInterval(timer);
  }, [choices.look, look]);
  return {
    /** The version for the button in the top bar. */
    news:
      choices.look && found && found.version !== choices.skipped ? found : null,
    found: open ? found : null,
    show: () => setOpen(true),
    close: () => setOpen(false),
    skip: () => {
      if (found) setChoices((c) => ({ ...c, skipped: found.version }));
      setOpen(false);
    },
    check: () => {
      setChoices((c) => ({ ...c, skipped: "" }));
      return look(true);
    },
    checking,
    answer,
    looks: choices.look,
    setLooks: (value: boolean) => setChoices((c) => ({ ...c, look: value })),
  };
}

/** The two rows about updates in the settings. */
export function UpdateSettings({
  updates,
}: {
  updates: ReturnType<typeof useUpdates>;
}) {
  return (
    <div className="setting-row update-setting">
      <label>
        <input
          type="checkbox"
          checked={updates.looks}
          onChange={(e) => updates.setLooks(e.target.checked)}
        />
        Tell me about new versions
      </label>
      <span role="status">{updates.answer}</span>
      <button
        className="secondary"
        disabled={updates.checking}
        onClick={() => void updates.check()}
      >
        {updates.checking ? "Checking…" : "Check for updates"}
      </button>
    </div>
  );
}

/** What is new, and the choice to update or not. */
export function UpdateDialog({
  update,
  warnings,
  onBefore,
  onSkip,
  onClose,
}: {
  update: Found;
  /** What the restart would interrupt. */
  warnings: string[];
  onBefore: () => void;
  onSkip: () => void;
  onClose: () => void;
}) {
  const [progress, setProgress] = useState<Progress | null>(null);
  const [error, setError] = useState("");
  const busy = progress !== null;
  const releases = notesSince(update.notes, update.current);
  const later = useRef<HTMLButtonElement>(null);
  useEffect(() => later.current?.focus(), []);
  useEffect(() => {
    const escape = (event: KeyboardEvent) => {
      if (event.key !== "Escape") return;
      event.stopImmediatePropagation();
      if (!busy) onClose();
    };
    window.addEventListener("keydown", escape, true);
    return () => window.removeEventListener("keydown", escape, true);
  }, [busy, onClose]);
  const install = async () => {
    setError("");
    setProgress({ received: 0, total: null });
    let stop: (() => void) | undefined;
    try {
      stop = await listen<Progress>("update-progress", ({ payload }) =>
        setProgress(payload),
      );
      onBefore();
      // The app restarts by itself when this worked.
      await call("update_install", { version: update.version });
    } catch (e) {
      setError(errorText(e));
      setProgress(null);
    } finally {
      stop?.();
    }
  };
  const share =
    progress?.total && Math.min(1, progress.received / progress.total);
  const page = () =>
    void openUrl(RELEASES).catch((e) => setError(errorText(e)));
  return (
    <div className="modal-backdrop" onClick={() => !busy && onClose()}>
      <section
        className="modal update-modal"
        role="dialog"
        aria-modal="true"
        aria-label="Update Levity"
        onClick={(e) => e.stopPropagation()}
      >
        <div className="modal-title">
          Levity {update.version} is out
          <button title="Close" disabled={busy} onClick={onClose}>
            <X size={16} />
          </button>
        </div>
        <p>You have version {update.current}.</p>
        <div className="update-notes" tabIndex={0}>
          {releases.length ? (
            releases.map((release) => (
              <div key={release.version}>
                {releases.length > 1 && <h3>Version {release.version}</h3>}
                {release.groups.map((group, i) => (
                  <div key={i}>
                    {group.title && <h4>{group.title}</h4>}
                    <ul>
                      {group.items.map((item, at) => (
                        <li key={at}>{item}</li>
                      ))}
                    </ul>
                  </div>
                ))}
              </div>
            ))
          ) : (
            <button className="update-page" onClick={page}>
              See what is new on GitHub
            </button>
          )}
        </div>
        {busy ? (
          <div className="update-progress" role="status">
            {share === 1
              ? "Installing… Levity restarts by itself."
              : share
                ? `Downloading… ${Math.floor(share * 100)}%`
                : "Downloading…"}
            <progress max={1} value={share || undefined} />
          </div>
        ) : (
          <>
            {(error || update.blocked) && (
              <div className="update-warning" role="alert">
                <TriangleAlert size={14} />
                <span>{error || update.blocked}</span>
              </div>
            )}
            {!update.blocked && warnings.length > 0 && (
              <div className="update-warning">
                <TriangleAlert size={14} />
                <span>{warnings.join(" ")}</span>
              </div>
            )}
          </>
        )}
        <div className="dialog-actions">
          <button className="update-skip" disabled={busy} onClick={onSkip}>
            Skip this version
          </button>
          <button
            ref={later}
            className="secondary"
            disabled={busy}
            onClick={onClose}
          >
            Not now
          </button>
          {update.blocked ? (
            <button className="commit" onClick={page}>
              Open the download page
            </button>
          ) : (
            <button
              className="commit"
              disabled={busy}
              onClick={() => void install()}
            >
              <Download size={13} />
              Update and restart
            </button>
          )}
        </div>
      </section>
    </div>
  );
}
