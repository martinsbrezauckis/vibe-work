/**
 * Converts renderer XML into React elements, or (drawings only) into SVG text for a picture. One filter decides what
 * survives: only passive SVG/MathML tags and attributes, with the id prefix, the limits and the url rule below.
 * The two outputs read what that filter kept; neither adds anything the filter dropped. Never inserts HTML.
 */
import { createElement, type ReactNode } from "react";
import { SaxesParser } from "saxes";
import type { Size } from "./diagramSize";

interface XmlElement {
  name: string;
  attributes: Record<string, string>;
  children: (XmlElement | string)[];
}

// A browser DOMParser can process SVG styles even in a detached XML document. This parser has
// no DOM or resource loader: upstream font imports and hostile tags are just strings to discard.
function parseXml(xml: string): XmlElement {
  const parser = new SaxesParser();
  const stack: XmlElement[] = [];
  let root: XmlElement | undefined;
  let count = 0;
  parser.on("opentag", (tag) => {
    if (++count > 12_000 || stack.length > 80) throw new Error("Drawing too large");
    const node: XmlElement = { name: tag.name, attributes: tag.attributes, children: [] };
    const parent = stack.at(-1);
    if (parent) parent.children.push(node);
    else root = node;
    stack.push(node);
  });
  parser.on("text", (text) => {
    stack.at(-1)?.children.push(text);
  });
  parser.on("closetag", () => {
    stack.pop();
  });
  parser.write(xml).close();
  if (!root) throw new Error("Missing drawing");
  return root;
}

const svgTags = new Set(
  "svg g path rect circle ellipse line polyline polygon text tspan defs marker title desc".split(
    " ",
  ),
);
const mathTags = new Set(
  "math semantics annotation mrow mi mn mo mtext mspace ms mfrac msqrt mroot mstyle merror mpadded mphantom mfenced menclose msub msup msubsup munder mover munderover mmultiscripts mprescripts none mtable mtr mtd".split(
    " ",
  ),
);
const svgAttrs = new Set(
  "viewBox width height x y x1 x2 y1 y2 dx dy cx cy r rx ry d points transform fill stroke stroke-width stroke-dasharray stroke-linecap stroke-linejoin opacity fill-opacity stroke-opacity font-size font-weight font-style text-anchor dominant-baseline markerWidth markerHeight refX refY orient markerUnits preserveAspectRatio".split(
    " ",
  ),
);
const mathAttrs = new Set(
  "display mathvariant mathsize mathcolor mathbackground stretchy symmetric largeop movablelimits fence separator accent accentunder form lspace rspace minsize maxsize width height depth voffset linethickness bevelled notation columnalign rowalign columnspacing rowspacing columnlines rowlines equalrows equalcolumns columnspan rowspan frame framespacing side scriptlevel displaystyle xmlns encoding".split(
    " ",
  ),
);
const camel: Record<string, string> = {
  "stroke-width": "strokeWidth",
  "stroke-dasharray": "strokeDasharray",
  "stroke-linecap": "strokeLinecap",
  "stroke-linejoin": "strokeLinejoin",
  "fill-opacity": "fillOpacity",
  "stroke-opacity": "strokeOpacity",
  "font-size": "fontSize",
  "font-weight": "fontWeight",
  "font-style": "fontStyle",
  "text-anchor": "textAnchor",
  "dominant-baseline": "dominantBaseline",
  "marker-end": "markerEnd",
  "marker-start": "markerStart",
};

function hasControls(value: string): boolean {
  for (let i = 0; i < value.length; i++) if (value.charCodeAt(i) < 32) return true;
  return false;
}

/** The filter's rule for an attribute value: no url(, backslash, angle bracket, outside scheme or control character. */
function refusedValue(value: string): boolean {
  return /url\s*\(|[\\<>]|(?:https?|data|javascript):/i.test(value) || hasControls(value);
}

/**
 * One part of a drawing that the filter kept. `attrs` hold XML names in source order. A `null` child marks a part the
 * filter dropped; the React output keeps those holes so that it stays exactly what it was before the split.
 */
interface Kept {
  name: string;
  key: number;
  attrs: [string, string][];
  root: boolean;
  children: (Kept | string | null)[];
}

/** Parse without a DOM or resource loader, then keep only the allowed drawing/math vocabulary. */
function filterDrawing(xml: string, kind: "svg" | "math", prefix: string): Kept {
  if (xml.length > 1_000_000 || /<!DOCTYPE|<!ENTITY/i.test(xml)) throw new Error("Invalid drawing");
  const doc = parseXml(xml);
  // KaTeX's outer span is packaging; the only allowed root is its MathML element.
  const root =
    kind === "math" && doc.name === "span"
      ? doc.children.find(
          (node): node is XmlElement => typeof node !== "string" && node.name === "math",
        )
      : doc;
  if (!root || root.name !== kind) throw new Error("Missing drawing");
  const tags = kind === "svg" ? svgTags : mathTags;
  const attrs = kind === "svg" ? svgAttrs : mathAttrs;
  let count = 0;
  const convert = (node: XmlElement | string, depth = 0): Kept | string | null => {
    if (++count > 12_000 || depth > 80) throw new Error("Drawing too large");
    if (typeof node === "string") return node;
    if (!tags.has(node.name)) return null;
    const key = count;
    const kept: [string, string][] = [];
    for (const [name, value] of Object.entries(node.attributes)) {
      if (kind === "svg" && name === "id" && /^[\w-]+$/.test(value))
        kept.push(["id", `${prefix}-${value}`]);
      if (kind === "svg" && /^(marker-start|marker-end)$/.test(name)) {
        const id = /^url\(#([\w-]+)\)$/.exec(value)?.[1];
        if (id) kept.push([name, `url(#${prefix}-${id})`]);
      }
      if (attrs.has(name) && !refusedValue(value)) kept.push([name, value]);
    }
    return {
      name: node.name,
      key,
      attrs: kept,
      root: node === root,
      children: node.children.map((child) => convert(child, depth + 1)),
    };
  };
  return convert(root) as Kept;
}

/** Parse without a DOM or resource loader, then rebuild only the allowed drawing/math vocabulary. */
export function passiveMarkup(
  xml: string,
  kind: "svg" | "math",
  prefix: string,
  label: string,
): ReactNode {
  const toReact = (node: Kept | string | null): ReactNode => {
    if (node === null || typeof node === "string") return node;
    const properties: Record<string, string | number | boolean> = { key: node.key };
    for (const [name, value] of node.attrs) properties[camel[name] ?? name] = value;
    if (node.root) {
      if (kind === "math") properties["aria-label"] = label;
      else {
        properties["aria-hidden"] = true;
        properties.focusable = "false";
      }
    }
    return createElement(node.name, properties, node.children.map(toReact));
  };
  return toReact(filterDrawing(xml, kind, prefix));
}

/** Gives the current value of a custom property (`--panel`), or nothing when it has none. */
export type TokenResolver = (name: string) => string | undefined;

/** The text escaped for element content. */
const escapeText = (text: string): string =>
  text.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;");
/** The text escaped for a double-quoted attribute value. */
const escapeValue = (text: string): string => escapeText(text).replace(/"/g, "&quot;");

/** The font a picture asks for: Inter when installed, else the system font (an image cannot use the app's loaded one). */
const PICTURE_FONT = "Inter, system-ui, sans-serif";

/**
 * The filter's second output: a drawing as SVG text for a picture. It writes only what the filter kept, with XML names
 * and escaped text, and replaces each custom-property reference in an attribute value by the value `resolve` gives. A value that is
 * empty, or that the filter's own value rule would refuse, or that still holds `var(`, stops it with an error: it
 * never exports a wrong colour. The root gets the picture's pixel size, a viewBox of the drawing's own size and a first
 * rectangle in the panel colour. `size.natural` must be the drawing's root width and height (the root's viewBox, if
 * any, must be the same); anything else throws. Text that merely looks like a token stays text.
 */
export function passiveSvgText(
  xml: string,
  prefix: string,
  resolve: TokenResolver,
  size: { natural: Size; pixels: Size },
): string {
  const tree = filterDrawing(xml, "svg", prefix);
  const { natural, pixels } = size;
  const own = new Map(tree.attrs);
  const numbers = (value: string | undefined): number[] => (value ?? "").split(/\s+/).map(Number);
  if (Number(own.get("width")) !== natural.width || Number(own.get("height")) !== natural.height)
    throw new Error("Drawing size differs from its root");
  const viewBox = own.get("viewBox");
  if (
    viewBox !== undefined &&
    numbers(viewBox).join(" ") !== `0 0 ${String(natural.width)} ${String(natural.height)}`
  )
    throw new Error("Drawing viewBox differs from its size");
  const unit = (value: number): string => String(value);
  const token = (name: string): string => {
    const value = resolve(name)?.trim();
    if (
      value === undefined ||
      value === "" ||
      /var\s*\(|url\s*\(/i.test(value) ||
      refusedValue(value)
    )
      throw new Error(`No usable value for ${name}`);
    return value;
  };
  const filled = (value: string): string => {
    const out = value.replace(/var\(\s*(--[\w-]+)\s*\)/g, (_all, name: string) => token(name));
    if (/var\s*\(/i.test(out)) throw new Error("Unresolved token in a drawing");
    return escapeValue(out);
  };
  const write = (node: Kept | string | null): string => {
    if (node === null) return "";
    if (typeof node === "string") return escapeText(node);
    const attributes = node.attrs.map(([name, value]) => ` ${name}="${filled(value)}"`).join("");
    const inner = node.children.map(write).join("");
    return inner === ""
      ? `<${node.name}${attributes}/>`
      : `<${node.name}${attributes}>${inner}</${node.name}>`;
  };
  // The raster dimensions round independently. Map the entire viewBox to them so the background reaches every edge.
  const rest = tree.attrs
    .filter(
      ([name]) =>
        name !== "width" &&
        name !== "height" &&
        name !== "viewBox" &&
        name !== "preserveAspectRatio",
    )
    .map(([name, value]) => ` ${name}="${filled(value)}"`)
    .join("");
  const background = `<rect x="0" y="0" width="${unit(natural.width)}" height="${unit(natural.height)}" fill="${escapeValue(token("--panel"))}"/>`;
  return `<svg xmlns="http://www.w3.org/2000/svg" width="${unit(pixels.width)}" height="${unit(pixels.height)}" viewBox="0 0 ${unit(natural.width)} ${unit(natural.height)}" preserveAspectRatio="none" font-family="${PICTURE_FONT}"${rest}>${background}${tree.children.map(write).join("")}</svg>`;
}
