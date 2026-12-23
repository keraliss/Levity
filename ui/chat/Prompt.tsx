import { useEffect, useMemo, useRef, useState } from "react";
import { Check, ListChecks, MessageCircleQuestion, X } from "lucide-react";
import type { Decision } from "../chatApi";
import { toolLabel, toolSummary, type ToolItem } from "./Message";
import { Markdown } from "./markdown";

type Option = { label: string; description?: string; preview?: string };
type Question = {
  question: string;
  header?: string;
  multiSelect?: boolean;
  options: Option[];
};

const record = (v: unknown): Record<string, unknown> =>
  v && typeof v === "object" && !Array.isArray(v)
    ? (v as Record<string, unknown>)
    : {};

/** Claude's AskUserQuestion: a question for the user, not a tool to allow. */
export const isQuestion = (item: ToolItem) => item.name === "AskUserQuestion";
export const isPlan = (item: ToolItem) => item.name === "ExitPlanMode";

export function questionsOf(item: ToolItem): Question[] {
  const list = record(item.args).questions;
  if (!Array.isArray(list)) return [];
  return list.flatMap((q) => {
    const r = record(q);
    if (typeof r.question !== "string") return [];
    return [
      {
        question: r.question,
        header: typeof r.header === "string" ? r.header : undefined,
        multiSelect: r.multiSelect === true,
        options: (Array.isArray(r.options) ? r.options : []).flatMap((o) => {
          const x = record(o);
          return typeof x.label === "string"
            ? [
                {
                  label: x.label,
                  description:
                    typeof x.description === "string"
                      ? x.description
                      : undefined,
                  preview:
                    typeof x.preview === "string" ? x.preview : undefined,
                },
              ]
            : [];
        }),
      },
    ];
  });
}
const answersOf = (item: ToolItem) =>
  record(record(item.args).answers) as Record<string, string>;

/** Focus the card when it appears, unless the user is typing somewhere. */
function useCardFocus<T extends HTMLElement>(enabled: boolean) {
  const ref = useRef<T>(null);
  useEffect(() => {
    if (!enabled) return;
    const active = document.activeElement;
    const typing =
      (active instanceof HTMLTextAreaElement ||
        active instanceof HTMLInputElement) &&
      active.value !== "";
    const elsewhere =
      active instanceof HTMLElement &&
      active !== document.body &&
      !active.closest(".chat-panel");
    if (!typing && !elsewhere) ref.current?.focus();
  }, [enabled]);
  return ref;
}

type Choice = { picked: string[]; other: string };

/** The questions Claude is waiting on, with one answer for each. */
export function QuestionCard({
  item,
  visible,
  onDecide,
}: {
  item: ToolItem;
  visible: boolean;
  onDecide: (callId: string, decision: Decision) => void;
}) {
  const questions = useMemo(() => questionsOf(item), [item]);
  const [choices, setChoices] = useState<Choice[]>(() =>
    questions.map(() => ({ picked: [], other: "" })),
  );
  const [step, setStep] = useState(0);
  const card = useCardFocus<HTMLDivElement>(visible);
  const at = Math.min(step, questions.length - 1);
  const question = questions[at];
  const choice = choices[at] ?? { picked: [], other: "" };
  const answer = (c: Choice | undefined) =>
    c ? [...c.picked, c.other.trim()].filter(Boolean).join(", ") : "";
  const answered = questions.map((_, i) => answer(choices[i]) !== "");
  const ready = answered.length > 0 && answered.every(Boolean);

  const update = (change: (c: Choice) => Choice) =>
    setChoices((all) => all.map((c, i) => (i === at ? change(c) : c)));
  const toggle = (label: string) =>
    update((c) =>
      question.multiSelect
        ? {
            ...c,
            picked: c.picked.includes(label)
              ? c.picked.filter((l) => l !== label)
              : // Keep the order of the options, not of the clicks.
                question.options
                  .map((o) => o.label)
                  .filter((l) => l === label || c.picked.includes(l)),
          }
        : { picked: [label], other: "" },
    );
  const dismiss = () =>
    onDecide(item.callId, {
      allow: false,
      message: "They closed the question without answering it",
    });
  /** Next unanswered question, or send when every one has an answer. */
  const advance = () => {
    if (ready) {
      onDecide(item.callId, {
        allow: true,
        answers: Object.fromEntries(
          questions.map((q, i) => [q.question, answer(choices[i])]),
        ),
      });
      return;
    }
    if (!answered[at]) return;
    const next = answered.findIndex((done) => !done);
    if (next >= 0) {
      setStep(next);
      card.current?.focus();
    }
  };

  if (!question)
    // Unknown shape: never leave Claude waiting without a way out.
    return (
      <div className="prompt-card" role="group" aria-label="Question">
        <div className="prompt-title">Claude asked something unreadable.</div>
        <div className="prompt-actions">
          <button type="button" className="prompt-secondary" onClick={dismiss}>
            Dismiss
          </button>
        </div>
      </div>
    );
  const preview = question.options.find(
    (o) => o.preview && choice.picked.includes(o.label),
  )?.preview;
  return (
    <div
      className="prompt-card"
      role="group"
      aria-label="Question from Claude"
      tabIndex={-1}
      ref={card}
      onKeyDown={(e) => {
        if (e.nativeEvent.isComposing) return;
        if (e.key === "Escape") {
          e.preventDefault();
          e.stopPropagation();
          dismiss();
          return;
        }
        const typing = e.target instanceof HTMLInputElement;
        if (e.key === "Enter" && !(e.target instanceof HTMLButtonElement)) {
          e.preventDefault();
          advance();
          return;
        }
        if (typing || e.metaKey || e.ctrlKey || e.altKey) return;
        const option = question.options[Number(e.key) - 1];
        if (/^[1-9]$/.test(e.key) && option) {
          e.preventDefault();
          toggle(option.label);
        } else if (e.key === "ArrowDown" || e.key === "ArrowUp") {
          const all = Array.from(
            card.current?.querySelectorAll<HTMLElement>(".prompt-option") ?? [],
          );
          const now = all.indexOf(document.activeElement as HTMLElement);
          const to =
            now < 0
              ? 0
              : (now + (e.key === "ArrowDown" ? 1 : all.length - 1)) %
                all.length;
          e.preventDefault();
          all[to]?.focus();
        }
      }}
    >
      <div className="prompt-head">
        <MessageCircleQuestion size={14} />
        {questions.length > 1 ? (
          <div className="prompt-steps" role="tablist" aria-label="Questions">
            {questions.map((q, i) => (
              <button
                type="button"
                role="tab"
                key={i}
                aria-selected={i === at}
                className={i === at ? "on" : ""}
                onClick={() => setStep(i)}
              >
                {answered[i] && <Check size={11} />}
                {q.header || `Question ${i + 1}`}
              </button>
            ))}
          </div>
        ) : (
          <span className="prompt-kicker">{question.header || "Question"}</span>
        )}
        <button
          type="button"
          className="prompt-close"
          aria-label="Dismiss question"
          title="Dismiss (Esc)"
          onClick={dismiss}
        >
          <X size={13} />
        </button>
      </div>
      <div className="prompt-title">
        {question.question}
        {question.multiSelect && (
          <span className="prompt-hint"> Choose any that apply.</span>
        )}
      </div>
      <div
        className="prompt-options"
        role={question.multiSelect ? "group" : "radiogroup"}
        aria-label={question.question}
      >
        {question.options.map((o, i) => {
          const on = choice.picked.includes(o.label);
          return (
            <button
              type="button"
              key={o.label}
              className={`prompt-option ${on ? "on" : ""}`}
              role={question.multiSelect ? "checkbox" : "radio"}
              aria-checked={on}
              onClick={() => toggle(o.label)}
              onKeyDown={(e) => {
                // Enter on a chosen option confirms it, like in the CLI.
                if (e.key !== "Enter") return;
                e.preventDefault();
                if (on && !question.multiSelect) advance();
                else toggle(o.label);
              }}
            >
              <span className={question.multiSelect ? "box" : "dot"}>
                {on && question.multiSelect && <Check size={10} />}
              </span>
              <span className="prompt-option-text">
                <b>{o.label}</b>
                {o.description && o.description !== o.label && (
                  <small>{o.description}</small>
                )}
              </span>
              {i < 9 && <kbd>{i + 1}</kbd>}
            </button>
          );
        })}
        <input
          className="prompt-other"
          aria-label="Other answer"
          placeholder="Something else…"
          value={choice.other}
          onChange={(e) => {
            const other = e.target.value;
            update((c) => ({
              picked: question.multiSelect || !other.trim() ? c.picked : [],
              other,
            }));
          }}
        />
      </div>
      {preview && <pre className="prompt-preview">{preview}</pre>}
      <div className="prompt-actions">
        <span className="prompt-hint">
          Number keys choose · Enter {ready ? "sends" : "continues"}
        </span>
        <button
          type="button"
          className="prompt-primary"
          disabled={!ready && !answered[at]}
          onClick={advance}
        >
          {ready || questions.length === 1 ? "Send answer" : "Next"}
        </button>
      </div>
    </div>
  );
}

/** A finished plan: approve it (and say how to go on) or send it back. */
export function PlanCard({
  item,
  visible,
  nextMode,
  onDecide,
}: {
  item: ToolItem;
  visible: boolean;
  /** The permission mode to continue in, and its name. */
  nextMode: [string, string];
  onDecide: (callId: string, decision: Decision) => void;
}) {
  const [feedback, setFeedback] = useState("");
  const card = useCardFocus<HTMLDivElement>(visible);
  const plan = record(item.args).plan;
  const reject = () =>
    onDecide(item.callId, {
      allow: false,
      message: feedback.trim()
        ? `They want changes to the plan first: ${feedback.trim()}`
        : "They want to keep planning. Ask what to change",
    });
  return (
    <div
      className="prompt-card plan"
      role="group"
      aria-label="Plan from Claude"
      tabIndex={-1}
      ref={card}
    >
      <div className="prompt-head">
        <ListChecks size={14} />
        <span className="prompt-kicker">Plan ready for review</span>
      </div>
      <div className="prompt-plan">
        <Markdown
          text={typeof plan === "string" && plan ? plan : "(The plan is empty)"}
        />
      </div>
      <input
        className="prompt-other"
        aria-label="Plan feedback"
        placeholder="What should change? (optional)"
        value={feedback}
        onChange={(e) => setFeedback(e.target.value)}
        onKeyDown={(e) => {
          if (e.key !== "Enter" || e.nativeEvent.isComposing) return;
          e.preventDefault();
          if (feedback.trim()) reject();
        }}
      />
      <div className="prompt-actions">
        <button type="button" className="prompt-secondary" onClick={reject}>
          {feedback.trim() ? "Send feedback" : "Keep planning"}
        </button>
        {nextMode[0] !== "manual" && (
          <button
            type="button"
            className="prompt-secondary"
            title="Start, and ask before every edit and command"
            onClick={() =>
              onDecide(item.callId, { allow: true, mode: "manual" })
            }
          >
            Approve, ask first
          </button>
        )}
        <button
          type="button"
          className="prompt-primary"
          title={`Start, with permission mode “${nextMode[1]}”`}
          onClick={() =>
            onDecide(item.callId, { allow: true, mode: nextMode[0] })
          }
        >
          Approve · {nextMode[1]}
        </button>
      </div>
    </div>
  );
}

/** A background agent's permission prompt: its own row may be far up the chat. */
export function ApprovalCard({
  item,
  agent,
  root,
  onDecide,
}: {
  item: ToolItem;
  agent: string;
  root?: string;
  onDecide: (callId: string, decision: Decision) => void;
}) {
  return (
    <div className="prompt-card slim" role="group" aria-label="Agent approval">
      <div className="prompt-title">
        <b>{agent}</b> wants to use {toolLabel(item.name)}
      </div>
      <pre className="prompt-preview">{toolSummary(item, root).target}</pre>
      <div className="prompt-actions">
        <button
          type="button"
          className="prompt-secondary"
          onClick={() => onDecide(item.callId, { allow: false })}
        >
          Deny
        </button>
        {item.always && (
          <button
            type="button"
            className="prompt-secondary"
            title={`Allow ${item.always} until this chat is closed`}
            onClick={() => onDecide(item.callId, { allow: true, always: true })}
          >
            Always allow
          </button>
        )}
        <button
          type="button"
          className="prompt-primary"
          onClick={() => onDecide(item.callId, { allow: true })}
        >
          Allow
        </button>
      </div>
    </div>
  );
}

/** A question in the transcript: what was asked and what was answered. */
export function QuestionRow({ item }: { item: ToolItem }) {
  const questions = questionsOf(item);
  const answers = answersOf(item);
  return (
    <div className="question-row" data-call={item.callId}>
      <MessageCircleQuestion size={13} />
      <div>
        {questions.map((q, i) => (
          <div key={i}>
            <span className="question-asked">{q.question}</span>
            <span className="question-answer">
              {answers[q.question] ??
                (item.status === "pending"
                  ? "Waiting for your answer…"
                  : item.status === "running"
                    ? "Answered"
                    : "Not answered")}
            </span>
          </div>
        ))}
        {!questions.length && (
          <span className="question-asked">{item.summary || "Question"}</span>
        )}
      </div>
    </div>
  );
}

/** A plan in the transcript. While it waits, the card above the composer has it. */
export function PlanRow({ item }: { item: ToolItem }) {
  const [open, setOpen] = useState(false);
  const plan = record(item.args).plan;
  const state =
    item.status === "pending"
      ? "Waiting for your decision…"
      : item.status === "ok" || item.status === "running"
        ? "Approved"
        : "Sent back";
  const readable = typeof plan === "string" && item.status !== "pending";
  return (
    <div className="question-row" data-call={item.callId}>
      <ListChecks size={13} />
      <div>
        <button
          type="button"
          className="plan-toggle"
          aria-expanded={open}
          disabled={!readable}
          onClick={() => setOpen(!open)}
        >
          <span className="question-asked">Plan</span>
          <span className="question-answer">{state}</span>
        </button>
        {open && readable && <Markdown text={plan} />}
      </div>
    </div>
  );
}
