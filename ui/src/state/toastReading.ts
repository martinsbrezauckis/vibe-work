/**
 * Reading policy shared by the toast view and its tests. Depends on notification types; called by
 * ToastItem. Information and warnings kept in the bell leave after a reading time (the bell keeps them); errors,
 * and warnings the bell does not keep, stay until dismissed.
 */
import { isBellKind, type ToastSpec } from "./notifications";

/**
 * Milliseconds to read a toast at roughly 200 words/minute, with time to notice it, or `null` when it stays until
 * dismissed. A warning gets a longer minimum and leaves only when the bell keeps it, so it is never lost.
 */
export function toastLifetime({ kind, text, bellKind }: ToastSpec): number | null {
  if (kind === "error" || (kind === "warn" && !isBellKind(bellKind))) return null;
  const words = text.trim().split(/\s+/u).filter(Boolean).length;
  // Long paths and identifiers also take reading time even without whitespace.
  const units = Math.max(words, Math.ceil(Array.from(text).length / 6));
  const read = 2000 + units * 300;
  return kind === "warn" ? Math.max(8000, read + 3000) : Math.max(5000, read);
}

const ELLIPSIS = "…";

function graphemeEnds(text: string): number[] {
  if (typeof Intl.Segmenter === "function") {
    const segments = new Intl.Segmenter(undefined, { granularity: "grapheme" }).segment(text);
    return Array.from(segments, ({ index, segment }) => index + segment.length);
  }
  let end = 0;
  return Array.from(text, (character) => (end += character.length));
}

/** Prefer a complete word or path. The first unbroken item can still use the available space. */
function shorten(text: string, end: number): string {
  let prefix = text.slice(0, end);
  if (/\S$/u.test(prefix) && /\S/u.test(text.charAt(end))) {
    const boundary = prefix.search(/\s+\S+$/u);
    if (boundary > 0) prefix = prefix.slice(0, boundary);
  }
  return prefix.trimEnd() + ELLIPSIS;
}

/** Conservative preview before layout is available; complete text always remains in history. */
export function initialToastPreview(text: string): string {
  const lines = text.split("\n").slice(0, 3).join("\n");
  const ends = graphemeEnds(lines);
  if (lines === text && ends.length <= 160) return text;
  return shorten(text, ends[158] ?? lines.length);
}

/**
 * Fits a preview and its truncation marker into three rendered lines using a hidden measuring span.
 * Width/font changes are handled by the calling view's ResizeObserver.
 */
export function measureToastPreview(text: string, element: HTMLElement): string {
  const width = element.getBoundingClientRect().width;
  const parent = element.parentElement;
  if (width <= 0 || parent === null) return initialToastPreview(text);
  const style = window.getComputedStyle(element);
  const lineHeight = Number.parseFloat(style.lineHeight);
  if (!Number.isFinite(lineHeight) || lineHeight <= 0) return initialToastPreview(text);
  const probe = document.createElement("span");
  probe.className = "toast-text toast-measure";
  probe.style.width = `${String(width)}px`;
  probe.style.font = style.font;
  probe.style.lineHeight = style.lineHeight;
  parent.append(probe);
  const fits = (value: string) => {
    probe.textContent = value;
    return probe.getBoundingClientRect().height <= lineHeight * 3 + 0.5;
  };
  try {
    if (fits(text)) return text;
    if (!fits(ELLIPSIS)) return "";
    const ends = graphemeEnds(text);
    let low = 0;
    let high = ends.length;
    while (low < high) {
      const middle = Math.ceil((low + high) / 2);
      if (fits(text.slice(0, ends[middle - 1]).trimEnd() + ELLIPSIS)) low = middle;
      else high = middle - 1;
    }
    const end = ends[low - 1] ?? 0;
    const preview = shorten(text, end);
    return fits(preview) ? preview : text.slice(0, end).trimEnd() + ELLIPSIS;
  } finally {
    probe.remove();
  }
}
