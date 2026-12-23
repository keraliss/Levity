import { useEffect, useState, useRef } from "react";
import {
  chatStart,
  chatSend,
  chatClose,
  localModels,
  modelsList,
  settingsGet,
  onChatEvent,
  type ChatConfig,
} from "./chatApi";

export type EditTarget = { from: number; to: number; source: string };

export function InlineEdit({
  target,
  path,
  projectPath,
  onClose,
  onApply,
}: {
  target: EditTarget;
  path: string;
  projectPath?: string;
  onClose: () => void;
  onApply: (replacement: string) => boolean;
}) {
  const [instruction, setInstruction] = useState("");
  const [config, setConfig] = useState<ChatConfig>();
  const [label, setLabel] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [proposal, setProposal] = useState<string>();
  const cancel = useRef(() => {});
  useEffect(() => {
    let live = true;
    async function load() {
      const settings = await settingsGet();
      const provider =
        settings.providers.find((p) => p.id === settings.defaultProvider) ??
        settings.providers[0];
      if (!provider)
        throw Error("Configure a model in Settings → Models & agents.");
      const model =
        settings.defaultModel ||
        (provider.kind === "managed"
          ? (await localModels())[0]?.path
          : (await modelsList(provider.id))[0]);
      if (!model)
        throw Error("Set a default model in Settings → Models & agents.");
      if (!live) return;
      setLabel(provider.name + " · " + model.split("/").pop());
      setConfig({
        provider: provider.id,
        model,
        agent: "local",
        tools: false,
        think: false,
        approval: "ask-all",
      });
    }
    void load().catch((e) => {
      if (live) setError(String(e));
    });
    return () => {
      live = false;
      cancel.current();
    };
  }, []);
  async function submit() {
    if (!config || busy || !instruction.trim()) return;
    setBusy(true);
    setError("");
    setProposal(undefined);
    let id = "",
      response = "",
      done = false;
    let unsubscribe = () => {};
    function cleanup() {
      done = true;
      unsubscribe();
      if (id) void chatClose(id).catch(() => {});
    }
    cancel.current = cleanup;
    function fail(message: string) {
      cleanup();
      setBusy(false);
      setError(message);
    }
    try {
      id = await chatStart(config);
      if (done) {
        cleanup();
        return;
      }
      unsubscribe = await onChatEvent(({ session, event }) => {
        if (done || session !== id) return;
        if (event.type === "delta") response += event.text;
        if (event.type === "notice" && event.level === "error")
          fail(event.text);
        if (event.type === "approval" || event.type === "tool_call")
          fail("Inline edits require a text-only response.");
        if (event.type === "turn_end") {
          if (!response.trim()) {
            fail("The model returned no suggestion.");
            return;
          }
          const fenced = response.trim().match(/^```[^\n]*\n([\s\S]*?)\n```$/);
          setProposal(fenced?.[1] ?? response);
          setBusy(false);
          cleanup();
        }
      });
      if (done) {
        unsubscribe();
        return;
      }
      await chatSend(
        id,
        [
          "Return ONLY the replacement text for the selection. No fences, explanation, or tools. Preserve indentation.",
          "File: " + path,
          "Instruction: " + instruction,
          "Selection:",
          target.source,
        ].join("\n"),
        undefined,
        projectPath,
      );
    } catch (e) {
      if (!done) fail(String(e));
    }
  }
  return (
    <form
      className="inline-edit"
      onSubmit={(e) => {
        e.preventDefault();
        void submit();
      }}
      onKeyDown={(e) => {
        if (e.key === "Escape") {
          e.preventDefault();
          e.stopPropagation();
          onClose();
        }
      }}
    >
      <div>
        <input
          autoFocus
          placeholder="Describe the edit…"
          value={instruction}
          disabled={busy}
          onChange={(e) => setInstruction(e.target.value)}
        />
        <button disabled={!config || busy || !instruction.trim()}>
          {busy ? "Generating…" : "Suggest edit"}
        </button>
        <button type="button" onClick={onClose}>
          Cancel
        </button>
      </div>
      {label && <small>{label} · Selection only · Tools off</small>}
      {error && <div role="alert">{error}</div>}
      {proposal !== undefined && (
        <>
          <section>
            <pre className="before">{target.source}</pre>
            <pre className="after">{proposal}</pre>
          </section>
          <button
            type="button"
            onClick={() => {
              if (onApply(proposal)) onClose();
              else
                setError(
                  "The selection changed. Select it again before applying.",
                );
            }}
          >
            Apply to draft
          </button>
        </>
      )}
    </form>
  );
}
