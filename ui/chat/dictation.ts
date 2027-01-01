export type Phrase = { text: string; end: number; complete: boolean };

/** One replaceable phrase in a draft. Audio offsets are in microphone samples. */
export function dictation(
  el: HTMLTextAreaElement,
  write: (value: string) => void,
) {
  let value = el.value;
  let checkpoint = value;
  let from = el.selectionStart;
  let to = el.selectionEnd;
  let offset = 0;
  let heard = false;
  let end = 0;

  function sync() {
    const next = el.value;
    const correcting =
      end > offset && el.selectionStart < to && el.selectionEnd >= from;
    if (next !== value || correcting) {
      // Keep dictation at its original location when correcting earlier words.
      // An edit freezes the preview and invalidates any outstanding revision.
      const suffix = value.slice(to);
      if (next.endsWith(suffix)) to = next.length - suffix.length;
      else if (!next.startsWith(value.slice(0, to))) to = el.selectionEnd;
      from = to;
      checkpoint = value = next;
      offset = end;
    }
    return offset;
  }

  return {
    sync,
    cancel() {
      sync();
      if (value !== checkpoint) write(checkpoint);
    },
    apply(requested: number, phrase: Phrase, focus: boolean) {
      if (sync() !== requested) return;
      const { text, complete } = phrase;
      if (text) {
        const before = value.slice(0, from);
        const after = value.slice(to);
        const left = /\S$/.test(before) ? " " : "";
        const right = /^\S/.test(after) ? " " : "";
        const follow =
          el.selectionEnd === to && (el.selectionStart === to || !heard);
        const insertion = left + text + right;
        if (value.slice(from, to) !== insertion) {
          el.setRangeText(insertion, from, to, "preserve");
          value = el.value;
          write(value);
        }
        from += left.length;
        to = from + text.length;
        if (follow) el.setSelectionRange(to, to);
        heard = true;
      }
      if (text || complete) end = phrase.end;
      if (complete) {
        offset = end;
        if (heard) from = to;
      }
      if (focus && heard) el.focus();
      return heard;
    },
  };
}
