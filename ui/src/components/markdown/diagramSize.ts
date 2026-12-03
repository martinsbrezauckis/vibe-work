/**
 * The natural size of a drawing: the root `width` and `height` that our own renderer writes (mermaid/svg.ts), read
 * from the worker's text and never from the passive copy. Shared by the picture maker and the Diagram tab; a drawing
 * without a positive size has none, and nothing guesses one.
 */

/** A size in drawing units (one unit is one pixel at 100 %). */
export interface Size {
  width: number;
  height: number;
}

const NUMBER = /^\d+(?:\.\d+)?$/;

/** The drawing's width and height, or null when either is missing, not a plain number or not above zero. */
export function naturalSize(svg: string): Size | null {
  const tag = /^<svg(\s[^>]*)?>/.exec(svg)?.[1];
  if (tag === undefined) return null;
  const read = (name: string): number => {
    const value = new RegExp(`\\s${name}="([^"]*)"`).exec(tag)?.[1];
    return value !== undefined && NUMBER.test(value) ? Number(value) : NaN;
  };
  const width = read("width");
  const height = read("height");
  return Number.isFinite(width) && Number.isFinite(height) && width > 0 && height > 0
    ? { width, height }
    : null;
}
