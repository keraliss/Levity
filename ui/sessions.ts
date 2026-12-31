import type { ChatState } from "./chatApi";

/** What an agent wants from the user, or the last thing it said. */
export type SessionNote = {
  kind: "question" | "plan" | "approval" | "answer";
  text: string;
};
export type SessionInfo = {
  state: ChatState;
  /** When the current work started. */
  since: number;
  note?: SessionNote;
  /** Ended while the user was looking at something else. */
  unseen?: boolean;
};

const busy = (state?: ChatState) =>
  state === "working" || state === "waiting" || state === "background";

export function nextInfo(
  before: SessionInfo | undefined,
  state: ChatState,
  note: SessionNote | undefined,
  watching: boolean,
  now: number,
): SessionInfo {
  const was = busy(before?.state);
  return {
    state,
    note,
    since: was && before ? before.since : now,
    unseen: !busy(state) && ((was && !watching) || Boolean(before?.unseen)),
  };
}

export type SessionGroup = "needs" | "working" | "quiet";
export const groupOf = (info?: SessionInfo): SessionGroup =>
  info?.state === "waiting" || info?.unseen
    ? "needs"
    : busy(info?.state)
      ? "working"
      : "quiet";

/** "Codex" + this: "asks: Which format should I keep?" */
export function sessionLine(info: SessionInfo) {
  const text = info.note?.text;
  const said = (words: string) => (text ? `${words}: ${text}` : words);
  if (info.state === "waiting")
    return info.note?.kind === "plan"
      ? "has a plan ready"
      : info.note?.kind === "question"
        ? said("asks")
        : said("needs approval");
  return info.state === "error" ? "stopped with an error" : said("is done");
}

export function elapsed(since: number, now: number) {
  const minutes = Math.floor((now - since) / 60_000);
  if (minutes < 1) return "now";
  return minutes < 60 ? `${minutes} min` : `${Math.floor(minutes / 60)} h`;
}
