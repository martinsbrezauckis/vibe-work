/**
 * How a byte count reads in words, everywhere: file sizes, changed-file sizes, library documents, the size of a protected
 * change and the progress of a download. One rule, 1024-based:
 * - under 1 KB: `0 B`, `512 B`;
 * - under 1 MB: whole KB rounded to the nearest, never less than `1 KB` for a size above zero (`1 KB`, `100 KB`);
 * - from 1 MB: MB with one decimal and no `.0` for a whole value (`5.1 MB`, `2 MB`);
 * - from 1 GB: GB the same way (`2.5 GB`).
 * A value that rounds up to the next unit reads in that unit (just under 1 MB is `1 MB`, not `1024 KB`).
 * Depends on: nothing. Called by: the Files tab, the Libraries page, protected changes, the Changes tab, the Git
 * confirmation, the marketplace install progress and the Vibe install offer.
 */

const KB = 1024;
const MB = KB * 1024;
const GB = MB * 1024;

/** One decimal, and none for a whole value: `5.1`, `2`. */
function decimal(value: number): string {
  const rounded = Math.round(value * 10) / 10;
  return Number.isInteger(rounded) ? String(rounded) : rounded.toFixed(1);
}

/** The size in words, by the rule in this file's header. */
export function sizeText(bytes: number): string {
  if (bytes < KB) return `${String(bytes)} B`;
  const kilobytes = Math.max(1, Math.round(bytes / KB));
  if (kilobytes < KB) return `${String(kilobytes)} KB`;
  const megabytes = decimal(bytes / MB);
  if (Number(megabytes) < KB) return `${megabytes} MB`;
  return `${decimal(bytes / GB)} GB`;
}
