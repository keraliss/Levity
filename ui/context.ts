// Transport limits in UTF-16 units. Provider tokenizers and cache rules differ.
function excerpt(text: string, limit: number) {
  if (text.length <= limit) return text;
  const gap = "\n[… omitted …]\n";
  const room = limit - gap.length;
  if (room < 3)
    return text.slice(0, Math.max(0, limit)).replace(/[\uD800-\uDBFF]$/, "");
  const front = Math.ceil(room * 0.6);
  return (
    text.slice(0, front).replace(/[\uD800-\uDBFF]$/, "") +
    gap +
    text.slice(front - room).replace(/^[\uDC00-\uDFFF]/, "")
  );
}

export function handoff(source: string, text: string, touched = "") {
  const files = [...new Set(touched.split("\n").filter(Boolean))];
  const paths = pathList(files);
  const note = paths ? "\n\nFiles touched by " + source + ":\n" + paths : "";
  return `Continue this work from ${source}. Check the files first, then do what is still open. If nothing is open, say so and stop.${note}\n\nThe last answer of ${source}:\n\n${excerpt(text, 10000)}`;
}

// Fit complete small files first. Large files share the remaining budget,
// retaining headers and trailing changes instead of starving later files.
export function diffContext(diff: string, limit = 16000) {
  if (diff.length <= limit) return diff;
  const files = diff.split(/(?=^diff --git )/m);
  const notice =
    "[Partial diff. Check omitted changes in the repository before drawing conclusions.]\n";
  if (limit <= notice.length) return notice.slice(0, Math.max(0, limit));
  let remaining = limit - notice.length - files.length;
  if (remaining < 100 * files.length)
    return notice + excerpt(diff, limit - notice.length);
  const parts = new Array<string>(files.length);
  const order = files
    .map((_, i) => i)
    .sort((a, b) => files[a].length - files[b].length);
  for (const [rank, i] of order.entries()) {
    const share = Math.floor(remaining / (files.length - rank));
    parts[i] = excerpt(files[i], share);
    remaining -= parts[i].length;
  }
  return notice + parts.join("\n");
}

function pathList(paths: string[]) {
  let result = "";
  for (const path of paths) {
    if (result.length + path.length + 3 > 1760)
      return result + "[More paths omitted]";
    result += "- " + path + "\n";
  }
  return result.trimEnd();
}

export function untrackedContext(paths: string[]) {
  return paths.length ? "\n\nUntracked files:\n" + pathList(paths) : "";
}
