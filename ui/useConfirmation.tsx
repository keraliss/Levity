import { useEffect, useRef, useState } from "react";
type Request = {
  title: string;
  message: string;
  label: string;
  resolve: (answer: boolean) => void;
};
export function useConfirmation() {
  const [request, setRequest] = useState<Request | null>(null);
  const pending = useRef<Request | null>(null);
  const confirm = (title: string, message: string, label = "Continue") =>
    new Promise<boolean>((resolve) => {
      pending.current?.resolve(false);
      const next = { title, message, label, resolve };
      pending.current = next;
      setRequest(next);
    });
  const answer = (accepted: boolean) => {
    pending.current?.resolve(accepted);
    pending.current = null;
    setRequest(null);
  };
  useEffect(() => () => pending.current?.resolve(false), []);
  useEffect(() => {
    if (!request) return;
    const escape = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        event.stopImmediatePropagation();
        answer(false);
      }
    };
    window.addEventListener("keydown", escape, true);
    return () => window.removeEventListener("keydown", escape, true);
  }, [request]);
  const dialog = request ? (
    <div
      className="modal-backdrop confirmation-backdrop"
      onClick={() => answer(false)}
    >
      <section
        className="modal"
        role="alertdialog"
        aria-modal="true"
        aria-label={request.title}
        onClick={(e) => e.stopPropagation()}
      >
        <div className="modal-title">{request.title}</div>
        <p>{request.message}</p>
        <div className="dialog-actions">
          <button autoFocus className="secondary" onClick={() => answer(false)}>
            Cancel
          </button>
          <button className="commit" onClick={() => answer(true)}>
            {request.label}
          </button>
        </div>
      </section>
    </div>
  ) : null;
  return { confirm, dialog };
}
