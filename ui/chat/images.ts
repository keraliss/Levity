import type { ImageAttachment } from "../chatApi";

/** Longest edge we send to a model. Larger images are scaled down. */
export const MAX_EDGE = 1568;
const MAX_BYTES = 4 * 1024 * 1024;

const readDataUrl = (blob: Blob) =>
  new Promise<string>((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => resolve(String(reader.result));
    reader.onerror = () => reject(reader.error ?? new Error("Read failed"));
    reader.readAsDataURL(blob);
  });

const decode = (url: string) =>
  new Promise<HTMLImageElement>((resolve, reject) => {
    const img = new Image();
    img.onload = () => resolve(img);
    img.onerror = () => reject(new Error("Not a readable image"));
    img.src = url;
  });

const split = (url: string) => {
  const m = url.match(/^data:([^;,]+)(?:;[^,]*)?;base64,(.*)$/);
  if (!m) throw new Error("Unexpected image encoding");
  return { mime: m[1], data: m[2] };
};

/**
 * Turn a pasted, dropped or picked file into an attachment: base64 without the
 * `data:` prefix, downscaled to MAX_EDGE on the long side. Screenshots stay PNG
 * (crisp text); photos and oversized results become JPEG.
 */
export async function toAttachment(file: File): Promise<ImageAttachment> {
  if (!file.type.startsWith("image/"))
    throw new Error(`${file.name || "File"} is not an image`);
  const url = await readDataUrl(file);
  const name = file.name || undefined;
  let img: HTMLImageElement;
  try {
    img = await decode(url);
  } catch {
    // Formats the webview cannot decode (e.g. HEIC) go through unchanged.
    return { ...split(url), name };
  }
  const long = Math.max(img.naturalWidth, img.naturalHeight);
  const keep =
    long <= MAX_EDGE &&
    file.size <= MAX_BYTES &&
    /^image\/(png|jpeg|gif|webp)$/.test(file.type);
  if (keep) return { ...split(url), name };
  const scale = Math.min(1, MAX_EDGE / long);
  const canvas = document.createElement("canvas");
  canvas.width = Math.max(1, Math.round(img.naturalWidth * scale));
  canvas.height = Math.max(1, Math.round(img.naturalHeight * scale));
  const ctx = canvas.getContext("2d");
  if (!ctx) return { ...split(url), name };
  ctx.imageSmoothingQuality = "high";
  ctx.drawImage(img, 0, 0, canvas.width, canvas.height);
  let out =
    file.type === "image/png"
      ? canvas.toDataURL("image/png")
      : canvas.toDataURL("image/jpeg", 0.88);
  // A huge PNG photo is still too big: fall back to JPEG.
  if (out.length * 0.75 > MAX_BYTES) out = canvas.toDataURL("image/jpeg", 0.85);
  return { ...split(out), name };
}

/** Image files from a clipboard or drag payload. */
export function imageFiles(list: DataTransfer | null): File[] {
  if (!list) return [];
  const files: File[] = [];
  for (const item of Array.from(list.items ?? [])) {
    if (item.kind === "file" && item.type.startsWith("image/")) {
      const f = item.getAsFile();
      if (f) files.push(f);
    }
  }
  if (!files.length)
    for (const f of Array.from(list.files ?? []))
      if (f.type.startsWith("image/")) files.push(f);
  return files;
}
