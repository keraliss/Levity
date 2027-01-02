import { useEffect, useRef, useState } from "react";
import { Terminal as XTerm } from "@xterm/xterm";
import { FitAddon } from "@xterm/addon-fit";
import { listen } from "@tauri-apps/api/event";
import { call } from "./ipc";
import { textScale } from "./useZoom";
import { isAppShortcut, isTerminalCopy } from "./keys";
import "@xterm/xterm/css/xterm.css";

/** xterm colours from the active theme's CSS variables (neutral fallbacks). */
function terminalTheme() {
  const css = getComputedStyle(document.documentElement);
  const v = (name: string, fallback: string) =>
    css.getPropertyValue(name).trim() || fallback;
  const light = css.colorScheme === "light";
  return {
    background: "#00000000",
    foreground: v("--text-primary", light ? "#1f1f1f" : "#d6d6d6"),
    cursor: v("--accent", "#e0a458"),
    cursorAccent: light ? "#fafafa" : "#151515",
    selectionBackground: light ? "#d6d6d6" : "#3a3a3a",
    // The standard yellow, green and white cannot be read on paper.
    ...(light && {
      black: "#2b251c",
      red: "#b0433a",
      green: "#2f7248",
      yellow: "#8f5a0e",
      blue: "#2a5db0",
      magenta: "#7b3fa0",
      cyan: "#1c6b78",
      white: "#6f665a",
      brightBlack: "#786e5f",
      brightRed: "#c04c42",
      brightGreen: "#37804f",
      brightYellow: "#9c650f",
      brightBlue: "#3468bd",
      brightMagenta: "#8a4cb0",
      brightCyan: "#227886",
      brightWhite: "#4b4337",
    }),
  };
}
export type SessionKind = "shell" | "claude" | "codex" | "agy";
export type SessionStatus = "starting" | "running" | "exited" | "error";
export function Terminal({
  onError,
  kind = "shell",
  cwd,
  visible = true,
  onStatus,
}: {
  onError: (error: string) => void;
  kind?: SessionKind;
  cwd?: string;
  visible?: boolean;
  onStatus?: (status: SessionStatus) => void;
}) {
  const host = useRef<HTMLDivElement>(null);
  const terminalRef = useRef<XTerm | null>(null);
  const fitRef = useRef<(() => void) | null>(null);
  const callbacks = useRef({ onError, onStatus });
  callbacks.current = { onError, onStatus };
  const [revision, setRevision] = useState(0);
  const [status, setStatus] = useState<SessionStatus>("starting");
  useEffect(() => {
    const term = new XTerm({
      fontFamily: '"SFMono-Regular", Menlo, monospace',
      fontSize: 12 * textScale(),
      lineHeight: 1.5,
      cursorBlink: true,
      scrollback: 10000,
      allowProposedApi: false,
      allowTransparency: true,
      theme: terminalTheme(),
    });
    // Follow the text size and the app theme: xterm paints on a canvas, so it needs real colours.
    const themeObserver = new MutationObserver(() => {
      const size = 12 * textScale();
      if (term.options.fontSize !== size) {
        term.options.fontSize = size;
        fitRef.current?.();
      }
      term.options.theme = terminalTheme();
    });
    themeObserver.observe(document.documentElement, {
      attributes: true,
      attributeFilter: ["data-theme", "style"],
    });
    terminalRef.current = term;
    // Let app shortcuts (toggle terminal, new tab, ...) bubble to the window
    // instead of being consumed by xterm while it has focus.
    term.attachCustomKeyEventHandler((e) => {
      if (!isTerminalCopy(e)) return !isAppShortcut(e);
      e.preventDefault();
      e.stopPropagation();
      if (e.type === "keydown" && term.hasSelection())
        void navigator.clipboard
          .writeText(term.getSelection())
          .catch((error) => callbacks.current.onError(String(error)));
      return false;
    });
    const fit = new FitAddon();
    term.loadAddon(fit);
    term.open(host.current!);
    let id: number | undefined;
    let disposed = false;
    let ended = false;
    const unlisteners: (() => void)[] = [];
    const pending: { id: number; data: number[] }[] = [];
    const exits = new Map<number, number | null>();
    const decoder = new TextDecoder();
    const update = (value: SessionStatus) => {
      if (!disposed) {
        setStatus(value);
        callbacks.current.onStatus?.(value);
      }
    };
    update("starting");
    const exit = (code: number | null) => {
      if (ended || disposed) return;
      ended = true;
      update("exited");
      term.write(
        `\r\n\x1b[90mSession ended${code !== null ? ` (exit ${code})` : ""}. Use Restart to open a new session.\x1b[0m\r\n`,
      );
    };
    const resize = () => {
      if (!host.current?.clientWidth || !host.current?.clientHeight) return;
      fit.fit();
      if (id !== undefined && !ended)
        void call("terminal_resize", {
          id,
          cols: term.cols,
          rows: term.rows,
        }).catch(() => {});
    };
    fitRef.current = resize;
    let writes = Promise.resolve();
    const input = term.onData((data) => {
      if (id !== undefined && !ended) {
        const session = id;
        writes = writes
          .then(() => call<void>("terminal_write", { id: session, data }))
          .catch((e) => {
            if (!disposed) callbacks.current.onError(String(e));
          });
      }
    });
    const observer = new ResizeObserver(resize);
    observer.observe(host.current!);
    void (async () => {
      const dataListener = await listen<{ id: number; data: number[] }>(
        "pty-data",
        ({ payload }) => {
          if (disposed) return;
          if (id === undefined) pending.push(payload);
          else if (payload.id === id)
            term.write(
              decoder.decode(new Uint8Array(payload.data), { stream: true }),
            );
        },
      );
      unlisteners.push(dataListener);
      const exitListener = await listen<{ id: number; code: number | null }>(
        "pty-exit",
        ({ payload }) => {
          if (disposed) return;
          if (id === undefined) exits.set(payload.id, payload.code);
          else if (payload.id === id) exit(payload.code);
        },
      );
      unlisteners.push(exitListener);
      if (disposed) {
        unlisteners.forEach((fn) => fn());
        return;
      }
      id = await call<number>("terminal_open", cwd ? { kind, cwd } : { kind });
      if (disposed) {
        await call("terminal_close", { id });
        return;
      }
      update("running");
      pending
        .filter((event) => event.id === id)
        .forEach((event) =>
          term.write(
            decoder.decode(new Uint8Array(event.data), { stream: true }),
          ),
        );
      // The listeners stay alive for the shell's lifetime. Release the startup
      // buffers, including any output received from other terminals.
      pending.length = 0;
      resize();
      if (exits.has(id)) exit(exits.get(id)!);
      exits.clear();
    })().catch((e) => {
      if (!disposed) {
        update("error");
        term.write(`\r\nUnable to start ${kind}: ${String(e)}\r\n`);
        callbacks.current.onError(String(e));
      }
    });
    return () => {
      disposed = true;
      observer.disconnect();
      themeObserver.disconnect();
      input.dispose();
      unlisteners.forEach((fn) => fn());
      if (id !== undefined) void call("terminal_close", { id }).catch(() => {});
      terminalRef.current = null;
      fitRef.current = null;
      term.dispose();
    };
  }, [kind, revision]);
  useEffect(() => {
    if (!visible) return;
    // The lazy import can finish after the user has started typing elsewhere.
    // Transfer focus from this terminal's controls, never on a later frame or PTY reply.
    const active = document.activeElement;
    const panel = host.current?.closest(".terminal-panel, .agent-live");
    if (
      active === document.body ||
      panel?.contains(active) ||
      (kind !== "shell" && active?.closest(".agent-tab"))
    )
      terminalRef.current?.focus();
    const frame = requestAnimationFrame(() => fitRef.current?.());
    return () => cancelAnimationFrame(frame);
  }, [visible, revision, kind]);
  return (
    <div className="terminal-session">
      <div
        className="terminal-canvas"
        ref={host}
        onPointerDown={() => terminalRef.current?.focus()}
      />
      {(status === "error" || status === "exited") && (
        <div className="terminal-restart">
          <span>
            {status === "error" ? "Session could not start" : "Session ended"}
          </span>
          <button onClick={() => setRevision((value) => value + 1)}>
            Restart{" "}
            {kind === "shell"
              ? "shell"
              : kind === "claude"
                ? "Claude Code"
                : "Codex"}
          </button>
        </div>
      )}
    </div>
  );
}
