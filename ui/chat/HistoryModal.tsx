import { useEffect, useState } from "react";
import { Pencil, Trash2, X } from "lucide-react";
import {
  chatDelete,
  chatHistory,
  chatRename,
  type ConversationSummary,
} from "../chatApi";
import { RenameField } from "../RenameField";

const agentLabel = {
  local: "Local",
  claude: "Claude",
  codex: "Codex",
  agy: "Antigravity",
};
const modelLabel = (c: ConversationSummary) =>
  (c.model.split(/[\\/]/).pop() ?? c.model).replace(/\.gguf$/i, "") ||
  "default model";

const nameOf = (c: ConversationSummary) => c.title || "Untitled";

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
  const [renaming, setRenaming] = useState<string | null>(null);
  const fail = (e: unknown) =>
    onError(String(e instanceof Error ? e.message : e));
  const rename = async (id: string, title?: string) => {
    setRenaming(null);
    if (!title) return;
    try {
      await chatRename(id, title);
      setItems(
        (list) => list?.map((c) => (c.id === id ? { ...c, title } : c)) ?? [],
      );
    } catch (e) {
      fail(e);
    }
  };
  useEffect(() => {
    chatHistory()
      .then(setItems)
      .catch((e) => {
        setItems([]);
        fail(e);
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
              {renaming === c.id && (
                <RenameField
                  name={c.title}
                  onDone={(title) => void rename(c.id, title)}
                />
              )}
              <button className="history-open" onClick={() => onOpen(c)}>
                <span className="history-title">{nameOf(c)}</span>
                <span className="history-meta">
                  <span className={`history-agent ${c.agent ?? "local"}`}>
                    <span className={`agent-dot ${c.agent ?? "local"}`} />
                    {agentLabel[c.agent ?? "local"]}
                  </span>
                  {modelLabel(c)} · {ago(c.updatedAt)}
                </span>
              </button>
              <button
                title="Rename chat"
                aria-label={`Rename ${nameOf(c)}`}
                onClick={() => setRenaming(c.id)}
              >
                <Pencil size={13} />
              </button>
              <button
                className="history-delete"
                title="Delete chat"
                aria-label={`Delete ${nameOf(c)}`}
                onClick={async () => {
                  if (
                    !(await confirm(
                      "Delete chat?",
                      `"${nameOf(c)}" will be permanently deleted.`,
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
                    fail(e);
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
