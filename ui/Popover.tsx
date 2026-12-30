import {
  useEffect,
  useLayoutEffect,
  useRef,
  type HTMLAttributes,
  type RefObject,
} from "react";
import { createPortal } from "react-dom";
import "./popover.css";

const GAP = 6;
const EDGE = 8;

/**
 * A menu next to `anchor` that always fits in the window. It is drawn outside its parents, so none
 * of them can cut it off, and scrolls when neither side of the anchor has room for all of it.
 */
export function Popover({
  anchor,
  align = "end",
  limit = 430,
  onClose,
  className = "",
  ...props
}: HTMLAttributes<HTMLDivElement> & {
  anchor: RefObject<HTMLElement | null>;
  /** The edge it shares with the anchor, or both of them. */
  align?: "start" | "end" | "stretch";
  /** Tallest it gets, in pixels. */
  limit?: number;
  /** For a click elsewhere or Escape. Without it, the owner closes it and keeps the focus. */
  onClose?: () => void;
}) {
  const ref = useRef<HTMLDivElement>(null);
  const close = useRef(onClose);
  close.current = onClose;

  const place = useRef(() => {});
  place.current = () => {
    const el = ref.current;
    const from = anchor.current;
    if (!el || !from) return;
    // The anchor is in a tab that is not shown.
    const shown = from.getClientRects().length > 0;
    el.style.display = shown ? "" : "none";
    if (!shown) return;
    const a = from.getBoundingClientRect();
    if (align === "stretch") el.style.width = a.width + "px";
    const wanted = Math.min(
      limit,
      el.scrollHeight + el.offsetHeight - el.clientHeight,
    );
    const above = a.top - GAP - EDGE;
    const below = window.innerHeight - a.bottom - GAP - EDGE;
    const up = above >= wanted || above >= below;
    el.style.maxHeight = Math.min(limit, up ? above : below) + "px";
    el.style.top = up ? "auto" : a.bottom + GAP + "px";
    el.style.bottom = up ? window.innerHeight - a.top + GAP + "px" : "auto";
    const left = align === "end" ? a.right - el.offsetWidth : a.left;
    const most = window.innerWidth - el.offsetWidth - EDGE;
    el.style.left = Math.max(EDGE, Math.min(left, most)) + "px";
  };
  useLayoutEffect(() => place.current());

  useEffect(() => {
    const el = ref.current;
    const from = anchor.current;
    if (!el || !from) return;
    const move = () => place.current();
    const resized = new ResizeObserver(move);
    resized.observe(el);
    resized.observe(from);
    window.addEventListener("resize", move);
    window.addEventListener("scroll", move, true);
    return () => {
      resized.disconnect();
      window.removeEventListener("resize", move);
      window.removeEventListener("scroll", move, true);
    };
  }, [anchor]);

  const closes = !!onClose;
  useEffect(() => {
    if (!closes) return;
    ref.current?.focus({ preventScroll: true });
    const away = (e: PointerEvent) => {
      const target = e.target as Node;
      if (!ref.current?.contains(target) && !anchor.current?.contains(target))
        close.current?.();
    };
    // Before the chat sees it, where Escape stops the agent.
    const escape = (e: KeyboardEvent) => {
      if (e.key !== "Escape" || !anchor.current?.getClientRects().length)
        return;
      e.preventDefault();
      e.stopPropagation();
      close.current?.();
      anchor.current
        ?.querySelector<HTMLElement>("[aria-expanded]")
        ?.focus({ preventScroll: true });
    };
    document.addEventListener("pointerdown", away, true);
    window.addEventListener("keydown", escape, true);
    return () => {
      document.removeEventListener("pointerdown", away, true);
      window.removeEventListener("keydown", escape, true);
    };
  }, [closes, anchor]);

  return createPortal(
    <div
      {...props}
      ref={ref}
      tabIndex={closes ? -1 : undefined}
      className={`popover ${className}`}
    />,
    document.body,
  );
}
