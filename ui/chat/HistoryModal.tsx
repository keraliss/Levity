import { useEffect, useState } from "react";
import { Trash2, X } from "lucide-react";
import { chatDelete, chatHistory, type ConversationSummary } from "../chatApi";

const agentLabel = {
  local: "Local",
  claude: "Claude",
  codex: "Codex",
  agy: "Antigravity",
};
const modelLabel = (c: ConversationSummary) =>
  (c.model.split(/[\\/]/).pop() ?? c.model).replace(/\.gguf$/i, "") ||
  "default model";

function ago(ms: number) {
  const s = Math.max(0, (Date.now() - ms) / 1000);
  if (s < 60) return "just now";
  if (s < 3600) return `${Math.floor(s / 60)} min ago`;
  if (s < 86400) return `${Math.floor(s / 3600)} h ago`;
  if (s < 86400 * 30) return `${Math.floor(s / 86400)} d ago`;
  return new Date(ms).toLocaleDateString();
}

export function HistoryModal({
  onClose,
  onOpen,
  onError,
  confirm,
}: {
  onClose: () => void;
  onOpen: (conversation: ConversationSummary) => void;
  onError: (error: string) => void;
  confirm: (title: string, message: string, label?: string) => Promise<boolean>;
}) {
  const [items, setItems] = useState<ConversationSummary[] | null>(null);
  useEffect(() => {
    chatHistory()
      .then(setItems)
      .catch((e) => {
        setItems([]);
        onError(String(e instanceof Error ? e.message : e));
      });
  }, []);
  return (
    <div className="modal-backdrop" onClick={onClose}>
      <section
        className="modal history-modal"
        role="dialog"
        aria-label="Chat history"
        onClick={(e) => e.stopPropagation()}
      >
        <div className="modal-title">
          Reopen a chat
          <button title="Close history" onClick={onClose}>
            <X size={16} />
          </button>
        </div>
        <div className="history-list">
          {items === null && <p className="muted">Loading…</p>}
          {items?.length === 0 && <p className="muted">No saved chats yet.</p>}
          {items?.map((c) => (
            <div className="history-row" key={c.id}>
              <button onClick={() => onOpen(c)}>
                <span className="history-title">{c.title || "Untitled"}</span>
                <span className="history-meta">
                  <span className={`history-agent ${c.agent ?? "local"}`}>
                    <span className={`agent-dot ${c.agent ?? "local"}`} />
                    {agentLabel[c.agent ?? "local"]}
                  </span>
                  {modelLabel(c)} · {ago(c.updatedAt)}
                </span>
              </button>
              <button
                title="Delete chat"
                aria-label={`Delete ${c.title}`}
                onClick={async () => {
                  if (
                    !(await confirm(
                      "Delete chat?",
                      `"${c.title}" will be permanently deleted.`,
                      "Delete chat",
                    ))
                  )
                    return;
                  try {
                    await chatDelete(c.id);
                    setItems(
                      (list) => list?.filter((x) => x.id !== c.id) ?? [],
                    );
                  } catch (e) {
                    onError(String(e instanceof Error ? e.message : e));
                  }
                }}
              >
                <Trash2 size={13} />
              </button>
            </div>
          ))}
        </div>
      </section>
    </div>
  );
}
