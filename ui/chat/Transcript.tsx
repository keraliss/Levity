import { memo, type ReactNode } from "react";
import type { ChatAgent, Decision, ImageAttachment } from "../chatApi";
import {
  isSubagentCall,
  Message,
  SubagentRow,
  Work,
  type ToolItem,
  type UiItem,
} from "./Message";
import { isPlan, isQuestion, PlanRow, QuestionRow } from "./Prompt";
import { startsTurn } from "./pages";

const agentsNote = (tools: { background?: boolean }[]) => {
  const n = tools.filter((t) => t.background).length;
  return n ? `${n} agent${n === 1 ? "" : "s"} still running` : undefined;
};

/** The conversation. Memoised, so typing in the composer costs nothing here. */
export const Transcript = memo(function Transcript({
  items: history,
  start,
  busy,
  kind,
  root,
  canRewind,
  lastUser,
  reveal,
  onDecide,
  onImage,
  onEdit,
  onRetry,
  onHandoff,
}: {
  items: UiItem[];
  start: number;
  busy: boolean;
  kind: ChatAgent;
  root?: string;
  canRewind: boolean;
  /** Index of the last user message, or -1. */
  lastUser: number;
  /** A subagent the user asked to see. */
  reveal: { callId: string; n: number } | null;
  onDecide: (callId: string, decision: Decision) => void;
  onImage: (image: ImageAttachment) => void;
  onEdit: () => void;
  onRetry: () => void;
  onHandoff?: (target: ChatAgent, text: string) => void;
}) {
  const items = start ? history.slice(start) : history;
  lastUser = Math.max(-1, lastUser - start);
  let lastTurn = 0;
  for (let i = items.length - 1; i > 0; i--)
    if (startsTurn(items[i])) {
      lastTurn = i;
      break;
    }
  // Consecutive tool calls render as one tight group.
  const rendered: ReactNode[] = [];
  let group: ReactNode[] = [];
  // The "work" of a turn: narration plus tool calls, before the answer.
  let work: {
    nodes: ReactNode[];
    tools: (ToolItem & { background?: boolean })[];
    start: number;
    turn: number;
  } | null = null;
  const turnMs = new Map<number, number>();
  const lastTool = new Map<number, number>();
  const flush = () => {
    if (!group.length) return;
    const el = (
      <div className="tool-group" key={`g${rendered.length}`}>
        {group}
      </div>
    );
    group = [];
    if (work) work.nodes.push(el);
    else rendered.push(el);
  };
  const endWork = () => {
    flush();
    if (!work) return;
    const w = work;
    work = null;
    if (!w.tools.length) {
      rendered.push(...w.nodes);
      return;
    }
    rendered.push(
      <Work
        key={`w${start + w.start}`}
        steps={w.tools.length}
        running={
          busy && w.turn === lastTurn && turnMs.get(w.turn) === undefined
        }
        ms={turnMs.get(w.turn)}
        // An approval must stay visible, also one inside a subagent. Agents
        // left running in the background are listed above the composer.
        force={w.tools.some(
          (t) =>
            t.status === "pending" ||
            (t.status === "running" && !t.background) ||
            t.callId === reveal?.callId ||
            nested.get(t.callId)?.some((c) => c.status === "pending"),
        )}
        note={agentsNote(w.tools)}
      >
        {w.nodes}
      </Work>,
    );
  };
  // Calls made inside a subagent render inside its block, not at top level.
  const callIds = new Set<string>();
  const nested = new Map<string, ToolItem[]>();
  for (const item of items) if (item.type === "tool") callIds.add(item.callId);
  for (const item of items)
    if (item.type === "tool" && item.parent && callIds.has(item.parent))
      if (nested.has(item.parent)) nested.get(item.parent)!.push(item);
      else nested.set(item.parent, [item]);
  let lastAssistant = -1;
  for (let i = items.length - 1; i > lastUser; i--)
    if (items[i].type === "assistant") {
      lastAssistant = i;
      break;
    }
  // Per turn: the answer is the last assistant text with no tool call after
  // it. Everything before it is progress, shown as the work section.
  const answerAt = new Map<number, number>();
  {
    let start = 0;
    lastTool.set(0, -1);
    const closeTurn = (end: number) => {
      let sawTool = false;
      for (let i = end - 1; i >= start; i--) {
        const it = items[i];
        if (it.type === "turn" && it.ms !== undefined) turnMs.set(start, it.ms);
        if (it.type === "tool") {
          if (!sawTool) lastTool.set(start, i);
          sawTool = true;
        } else if (
          it.type === "assistant" &&
          it.text &&
          !sawTool &&
          !answerAt.has(start)
        )
          answerAt.set(start, i);
      }
      if (!answerAt.has(start)) answerAt.set(start, -1);
    };
    items.forEach((item, i) => {
      if (!startsTurn(item)) return;
      if (i > 0) closeTurn(i);
      start = i;
      lastTool.set(i, -1);
    });
    closeTurn(items.length);
  }
  let turnStartAt = 0;
  items.forEach((item, i) => {
    if (startsTurn(item)) {
      endWork();
      turnStartAt = i;
    }
    if (item.type === "tool" && item.parent && callIds.has(item.parent)) return;
    const answer = answerAt.get(turnStartAt) ?? -1;
    const index = start + i;
    const key =
      item.type === "assistant"
        ? `a${item.id}-${index}`
        : item.type === "tool"
          ? `t${item.callId}-${index}`
          : `${item.type}${index}`;
    const inWork =
      (item.type === "tool" || item.type === "assistant") &&
      (answer < 0 || i < answer);
    const toolFollows = i < (lastTool.get(turnStartAt) ?? -1);
    const node =
      item.type === "tool" &&
      (isSubagentCall(item) || nested.has(item.callId)) ? (
        <SubagentRow
          key={key}
          item={item}
          calls={nested.get(item.callId) ?? []}
          root={root}
          reveal={reveal?.callId === item.callId ? reveal.n : undefined}
          onApprove={onDecide}
        />
      ) : item.type === "tool" && isQuestion(item) ? (
        <QuestionRow key={key} item={item} />
      ) : item.type === "tool" && isPlan(item) ? (
        <PlanRow key={key} item={item} />
      ) : (
        <Message
          key={key}
          item={item}
          root={root}
          currentAgent={kind}
          onApprove={onDecide}
          onImage={onImage}
          onEdit={canRewind && i === lastUser ? onEdit : undefined}
          onRetry={canRewind && i === lastAssistant ? onRetry : undefined}
          onHandoff={onHandoff}
          progress={inWork && item.type === "assistant" && toolFollows}
        />
      );
    if (inWork) {
      if (!work) work = { nodes: [], tools: [], start: i, turn: turnStartAt };
      if (item.type === "tool") {
        group.push(node);
        work.tools.push(item);
      } else {
        flush();
        work.nodes.push(node);
      }
      return;
    }
    endWork();
    rendered.push(node);
  });
  // A turn still going keeps its work open.
  endWork();
  return <>{rendered}</>;
});
