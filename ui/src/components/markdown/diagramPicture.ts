/**
 * Makes a PNG of a finished diagram, safely. The picture comes from the passive filter's text output (never from the
 * worker's raw SVG text), coloured as the window shows it and on the panel colour. The text is checked once more
 * before it is loaded as an image through a `data:` address (the content security policy allows no `blob:`); a
 * picture that fails any check is refused, never repaired, and a blank or foreign-tainted canvas is never turned
 * into a file. Depends on: passiveMarkup (the filter), diagramSize. Called by: the Diagram tab, loaded on demand.
 */
import { naturalSize, type Size } from "./diagramSize";
import { passiveSvgText } from "./passiveMarkup";

/** Largest PNG the window sends (the core checks again after decoding). */
export const MAX_PICTURE_BYTES = 4_194_304;
/** Longest side of the picture, and its pixel budget (writing and reading back share the native 5 seconds). */
const MAX_SIDE = 8192;
const MAX_PIXELS = 8_000_000;
/** Sharp pasting: normal diagrams are exported at 2x. */
const MAX_SCALE = 2;
const LOAD_LIMIT_MS = 10_000;
/** Rows read per step when looking for a second colour, so a huge picture never needs all its pixels at once. */
const BAND_ROWS = 256;
/** The prefix of ids inside the picture (the filter scopes every id and arrow reference with it). */
const ID_PREFIX = "d";

/**
 * The picture's size: 2x when that fits, smaller for the 8192 side bound and the 8 million pixel budget. Both sides
 * round down, with a minimum of 1. `scale` is the ratio actually chosen (below 1: smaller than full size).
 */
export function pictureSize(natural: Size): Size & { scale: number } {
  const scale = Math.min(
    MAX_SCALE,
    MAX_SIDE / natural.width,
    MAX_SIDE / natural.height,
    Math.sqrt(MAX_PIXELS / (natural.width * natural.height)),
  );
  return {
    width: Math.max(1, Math.floor(natural.width * scale)),
    height: Math.max(1, Math.floor(natural.height * scale)),
    scale,
  };
}

const FORBIDDEN_TAGS =
  /^(script|style|image|use|foreignobject|a|iframe|object|embed|link|img|animate|set)$/i;

/**
 * The last check before an image is loaded: the picture text must be a plain run of tags and escaped text, with no
 * script, style, image, use or foreignObject tag, no link or handler attribute, and no `url(` that does not point
 * inside the drawing. It repeats the filter's result on purpose, so that a later change to the filter cannot quietly
 * make an unsafe picture. Throws on anything else.
 */
export function assertSafePicture(picture: string): void {
  if (!picture.startsWith("<svg ") || !picture.endsWith("</svg>")) throw new Error("Not a drawing");
  const tag = /<(\/?)([A-Za-z][\w-]*)((?:\s+[^\s=/>"'<]+="[^"<>]*")*)\s*(\/?)>/y;
  let at = 0;
  while (at < picture.length) {
    if (picture[at] !== "<") {
      // Text: its angle brackets are escaped, so a bare one is markup the check cannot read.
      const end = picture.indexOf("<", at);
      const text = picture.slice(at, end === -1 ? picture.length : end);
      if (text.includes(">")) throw new Error("Unreadable picture text");
      at += text.length;
      continue;
    }
    tag.lastIndex = at;
    const match = tag.exec(picture);
    if (match === null) throw new Error("Unreadable picture text");
    const [whole, closing, name = "", attributes = "", selfClosing] = match;
    if (FORBIDDEN_TAGS.test(name)) throw new Error(`Forbidden tag ${name}`);
    if (closing === "/" && (attributes !== "" || selfClosing === "/"))
      throw new Error("Bad closing tag");
    for (const attribute of attributes.matchAll(/\s+([^\s=/>"'<]+)="([^"<>]*)"/g)) {
      const [, attributeName = "", value = ""] = attribute;
      if (/^(on|style$|src$|xlink:)|(^|:)href$/i.test(attributeName))
        throw new Error(`Forbidden attribute ${attributeName}`);
      if (/url\s*\(/i.test(value) && !/^url\(#[\w-]+\)$/.test(value))
        throw new Error("A reference leaves the drawing");
    }
    at += whole.length;
  }
}

/** Loads the picture text as an image through a `data:` address, within the time limit. */
function loadImage(picture: string): Promise<HTMLImageElement> {
  return new Promise((resolve, reject) => {
    const image = new Image();
    const timer = setTimeout(() => {
      image.onload = null;
      image.onerror = null;
      reject(new Error("The picture took too long to load"));
    }, LOAD_LIMIT_MS);
    image.onload = () => {
      clearTimeout(timer);
      resolve(image);
    };
    image.onerror = () => {
      clearTimeout(timer);
      reject(new Error("The picture could not be loaded"));
    };
    image.src = `data:image/svg+xml;charset=utf-8,${encodeURIComponent(picture)}`;
  });
}

/** Refuses a picture that is transparent in its corner or has one colour only (a drawing that did not paint). */
function assertPainted(context: CanvasRenderingContext2D, size: Size): void {
  // Reading pixels also throws when the webview treats the image as foreign and tainted the canvas.
  if (context.getImageData(0, 0, 1, 1).data[3] !== 255)
    throw new Error("The picture has no background");
  let reference: number | undefined;
  for (let top = 0; top < size.height; top += BAND_ROWS) {
    const { data } = context.getImageData(
      0,
      top,
      size.width,
      Math.min(BAND_ROWS, size.height - top),
    );
    const pixels = new Uint32Array(data.buffer, data.byteOffset, data.length / 4);
    reference ??= pixels[0];
    for (const pixel of pixels) if (pixel !== reference) return;
  }
  throw new Error("The picture is blank");
}

/** Base64 of the bytes, without a `data:` prefix. */
function base64(bytes: Uint8Array): string {
  let text = "";
  for (let i = 0; i < bytes.length; i += 0x2000)
    text += String.fromCharCode(...bytes.subarray(i, i + 0x2000));
  return btoa(text);
}

/**
 * A PNG of the drawing `svg` (the worker's SVG text), in the colours `wrapper` shows now. `png` is base64 without a
 * `data:` prefix; `scale` is below 1 when the drawing is so large that the picture is smaller than full size. Throws
 * when no safe picture can be made: nothing is loaded, copied or saved from a picture that did not pass.
 */
export async function makeDiagramPicture(
  svg: string,
  wrapper: HTMLElement,
): Promise<{ png: string; scale: number }> {
  const natural = naturalSize(svg);
  if (natural === null) throw new Error("The drawing has no size");
  const { scale, ...pixels } = pictureSize(natural);
  const style = getComputedStyle(wrapper);
  const picture = passiveSvgText(svg, ID_PREFIX, (name) => style.getPropertyValue(name), {
    natural,
    pixels,
  });
  assertSafePicture(picture);
  const image = await loadImage(picture);
  const canvas = document.createElement("canvas");
  try {
    canvas.width = pixels.width;
    canvas.height = pixels.height;
    const context = canvas.getContext("2d");
    if (context === null) throw new Error("No canvas");
    context.imageSmoothingQuality = "high";
    context.drawImage(image, 0, 0, pixels.width, pixels.height);
    assertPainted(context, pixels);
    const blob = await new Promise<Blob | null>((done) => {
      canvas.toBlob(done, "image/png");
    });
    if (blob === null) throw new Error("The PNG could not be made");
    if (blob.size > MAX_PICTURE_BYTES) throw new Error("The PNG is over 4 MiB");
    return { png: base64(new Uint8Array(await blob.arrayBuffer())), scale };
  } finally {
    // Free the pixels at once, whatever happened.
    canvas.width = 0;
    canvas.height = 0;
  }
}
