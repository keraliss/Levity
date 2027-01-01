import {
  useEffect,
  useRef,
  useState,
  type RefObject,
  type CSSProperties,
} from "react";
import { listen } from "@tauri-apps/api/event";
import { LoaderCircle, Mic, Square, X } from "lucide-react";
import { dictation, type Phrase } from "./dictation";
import { call, desktop } from "../ipc";

type Status = {
  installed: boolean;
  /** Set while the model is downloading. */
  percent: number | null;
  problem: string | null;
};
export type Phase = "idle" | "starting" | "recording" | "writing";

const LIMIT_SECONDS = 600;
const reason = (e: unknown) => (e instanceof Error ? e.message : String(e));
const clock = (seconds: number) =>
  `${Math.floor(seconds / 60)}:${String(seconds % 60).padStart(2, "0")}`;

/** The microphone of the message box. The first click offers the speech model. */
export function VoiceInput({
  visible,
  disabled,
  onText,
  composer,
  phase,
  setPhase,
}: {
  visible: boolean;
  disabled: boolean;
  composer: RefObject<HTMLTextAreaElement | null>;
  phase: Phase;
  setPhase: (phase: Phase) => void;
  onText: (text: string) => void;
}) {
  const draft = useRef<ReturnType<typeof dictation> | null>(null);
  const [status, setStatus] = useState<Status | null>(null);
  const [open, setOpen] = useState(false);
  const [note, setNote] = useState("");
  const [seconds, setSeconds] = useState(0);
  const [level, setLevel] = useState(0);
  const root = useRef<HTMLSpanElement>(null);
  const recording = useRef<number | null>(null);
  /** Changes when a recording is cancelled, so that its late answers are ignored. */
  const turn = useRef(0);
  const shown = useRef(visible);
  shown.current = visible;
  const write = useRef(onText);
  write.current = onText;

  const say = (text: string) => {
    setNote(text);
    setOpen(true);
  };

  const start = async () => {
    const mine = ++turn.current;
    setOpen(false);
    setNote("");
    setSeconds(0);
    setLevel(0);
    setPhase("starting");
    try {
      const id = await call<number>("voice_start");
      // Cancelled, or the tab was left, while macOS asked for permission.
      if (mine !== turn.current || !shown.current) {
        void call("voice_cancel", { id }).catch(() => {});
        if (mine === turn.current) setPhase("idle");
        return;
      }
      draft.current = dictation(composer.current!, (value) =>
        write.current(value),
      );
      recording.current = id;
      setPhase("recording");
    } catch (e) {
      if (mine !== turn.current) return;
      setPhase("idle");
      say(reason(e));
    }
  };
  const cancel = (discard = true) => {
    if (discard) draft.current?.cancel();
    draft.current = null;
    turn.current++;
    const id = recording.current;
    recording.current = null;
    if (id !== null) void call("voice_cancel", { id }).catch(() => {});
    setPhase("idle");
  };
  const finish = async () => {
    const id = recording.current;
    if (id === null) return;
    const mine = turn.current;
    recording.current = null;
    setPhase("writing");
    await update(id, mine, true);
    if (mine === turn.current) {
      draft.current = null;
      setPhase("idle");
    }
  };
  const update = async (id: number, mine: number, finish: boolean) => {
    const editor = draft.current!;
    const offset = editor.sync();
    try {
      const phrase = await call<Phrase>("voice_transcribe", {
        id,
        offset,
        finish,
      });
      if (mine !== turn.current || (!finish && recording.current !== id))
        return;
      const heard = editor.apply(offset, phrase, finish && shown.current);
      if (finish && heard === false)
        say("No speech was heard. Try again a little closer.");
    } catch (e) {
      if (mine !== turn.current || (!finish && recording.current !== id))
        return;
      cancel(false);
      say(reason(e));
    }
  };
  const actions = useRef({ finish, cancel, update });
  actions.current = { finish, cancel, update };

  const click = async () => {
    if (phase === "recording") return void finish();
    if (phase !== "idle") return cancel();
    if (open) return setOpen(false);
    try {
      const now = await call<Status>("voice_status");
      setStatus(now);
      if (now.installed) await start();
      else {
        setNote("");
        setOpen(true);
      }
    } catch (e) {
      say(reason(e));
    }
  };

  useEffect(() => {
    if (!desktop) return;
    const stop = listen<Status>("voice-status", (e) => setStatus(e.payload));
    return () => void stop.then((off) => off()).catch(() => {});
  }, []);
  // Never listen in a tab that nobody sees.
  useEffect(() => {
    if (!visible) void actions.current.finish();
  }, [visible]);
  useEffect(() => () => actions.current.cancel(false), []);
  useEffect(() => {
    if (phase !== "recording") return;
    const began = Date.now();
    let pending = false;
    const preview = window.setInterval(() => {
      const id = recording.current;
      if (id === null || pending) return;
      pending = true;
      void actions.current.update(id, turn.current, false).finally(() => {
        pending = false;
      });
    }, 700);
    const timer = window.setInterval(() => {
      const id = recording.current;
      if (id === null) return;
      const passed = Math.floor((Date.now() - began) / 1000);
      setSeconds(passed);
      if (passed >= LIMIT_SECONDS) return void actions.current.finish();
      call<number>("voice_level", { id }).then(setLevel, (e) => {
        if (recording.current !== id) return;
        actions.current.cancel(false);
        say(reason(e));
      });
    }, 100);
    return () => {
      window.clearInterval(timer);
      window.clearInterval(preview);
    };
  }, [phase]);
  useEffect(() => {
    if (phase === "idle" || !visible) return;
    // Capture phase, so Escape stops the microphone instead of the agent.
    const escape = (e: KeyboardEvent) => {
      if (e.key !== "Escape") return;
      e.preventDefault();
      e.stopPropagation();
      actions.current.cancel();
    };
    window.addEventListener("keydown", escape, true);
    return () => window.removeEventListener("keydown", escape, true);
  }, [phase, visible]);
  useEffect(() => {
    if (!open) return;
    const away = (e: MouseEvent) => {
      if (!root.current?.contains(e.target as Node)) setOpen(false);
    };
    document.addEventListener("mousedown", away);
    return () => document.removeEventListener("mousedown", away);
  }, [open]);

  const label = {
    idle: "Voice input",
    starting: "Cancel voice input",
    recording: "Stop dictation",
    writing: "Cancel voice input",
  }[phase];
  return (
    <span className="voice" ref={root}>
      {phase === "recording" && (
        <>
          <button
            type="button"
            className="tool-button"
            aria-label="Discard recording"
            title="Discard (Esc)"
            onClick={() => cancel()}
          >
            <X size={13} />
          </button>
          <span className="voice-time">{clock(seconds)}</span>
        </>
      )}
      <button
        type="button"
        className={`tool-button voice-button ${phase}`}
        style={{ "--level": level } as CSSProperties}
        aria-label={label}
        title={label}
        disabled={disabled && phase === "idle"}
        onClick={() => void click()}
      >
        {phase === "idle" ? (
          <Mic size={14} />
        ) : phase === "recording" ? (
          <Square size={10} fill="currentColor" />
        ) : (
          <LoaderCircle size={14} className="spin" />
        )}
      </button>
      {open && (
        <div
          className="context-pop voice-pop"
          role="dialog"
          aria-label="Voice input"
        >
          {note ? (
            <div role="alert">{note}</div>
          ) : status?.installed ? (
            <>
              <div className="context-pop-line">
                <b>Voice input is ready</b>
              </div>
              <div className="context-pop-sub">
                Click the microphone, speak, and click it again.
              </div>
              <button
                type="button"
                className="context-compact"
                onClick={() => void start()}
              >
                Start speaking
              </button>
            </>
          ) : status?.percent != null ? (
            <>
              <div className="context-pop-line">
                <b>Downloading… {status.percent}%</b>
              </div>
              <progress max={100} value={status.percent} />
              <button
                type="button"
                className="context-compact"
                onClick={() => void call("voice_download_cancel")}
              >
                Cancel
              </button>
            </>
          ) : (
            <>
              <div className="context-pop-line">
                <b>Speak instead of typing</b>
              </div>
              <div className="context-pop-sub">
                Needs a speech model (Whisper small, 190 MB), downloaded once.
                Your voice never leaves this computer.
              </div>
              {status?.problem && (
                <div className="voice-problem" role="alert">
                  {status.problem}
                </div>
              )}
              <button
                type="button"
                className="context-compact"
                onClick={() =>
                  void call("voice_download").catch((e) => say(reason(e)))
                }
              >
                Download (190 MB)
              </button>
            </>
          )}
        </div>
      )}
    </span>
  );
}
