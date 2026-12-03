/**
 * The drawing state of one Mermaid source, shared by the chat block and the Diagram tab: each finished source is drawn
 * once in its own worker (2 second limit, `diagramWorkerClient`), converted to passive React elements, and kept with
 * the worker's SVG text (for a picture) and its natural size. While `active` is false (a message still streams) nothing
 * is drawn and nothing is observed. A refused or failed drawing keeps only the drawing code's own reason.
 * Depends on: diagramWorkerClient and passiveMarkup (loaded on demand), diagramFloor, diagramSize.
 * Called by: MermaidBlock, DiagramTab.
 */
import { type ReactNode, useEffect, useId, useState } from "react";
import { drawingFloorClasses } from "./diagramFloor";
import { naturalSize, type Size } from "./diagramSize";

const REFUSALS = new Set(["DiagramInputError", "DiagramLimitError", "DiagramUnsupportedError"]);

/** The drawing code's own refusal sentence (it names the line or the bound); anything else gets no guessed reason. */
function refusalReason(error: unknown): string | null {
  if (!(error instanceof Error) || !REFUSALS.has(error.name)) return null;
  const text = trimRefusal(error.message.trim());
  return text === "" ? null : `${text.length > 140 ? `${text.slice(0, 140)}…` : text}.`;
}

/** Trim punctuation once, without retrying a suffix regex at every earlier dot. */
function trimRefusal(message: string): string {
  let end = message.length;
  while (end > 0 && /[.\s]/.test(message[end - 1] ?? "")) end--;
  return message.slice(0, end);
}

/** The outcome for one source. `drawing` is null when it failed. */
export interface DiagramResult {
  source: string;
  drawing: ReactNode;
  /** The worker's SVG text: for a picture and the natural size only, never put in the page. */
  svg: string;
  floor: string | null;
  /** The drawing's own width and height; null when the drawing does not carry a positive size. */
  natural: Size | null;
  reason: string | null;
}

/** The result for `source`, or null while it is not drawn (streaming, being drawn, or the source changed). */
export function useDiagram(source: string, active: boolean): DiagramResult | null {
  const id = useId().replace(/[^a-z0-9]/gi, "");
  const [result, setResult] = useState<DiagramResult | null>(null);
  useEffect(() => {
    if (!active) return;
    let live = true;
    const controller = new AbortController();
    void Promise.all([import("./diagramWorkerClient"), import("./passiveMarkup")])
      .then(async ([renderer, markup]) => {
        const svg = await renderer.drawDiagramInWorker(source, controller.signal);
        return {
          drawing: markup.passiveMarkup(svg, "svg", id, source),
          svg,
          floor: drawingFloorClasses(svg),
          natural: naturalSize(svg),
        };
      })
      .then(({ drawing, svg, floor, natural }) => {
        if (live) setResult({ source, drawing, svg, floor, natural, reason: null });
      })
      .catch((error: unknown) => {
        if (live)
          setResult({
            source,
            drawing: null,
            svg: "",
            floor: null,
            natural: null,
            reason: refusalReason(error),
          });
      });
    return () => {
      live = false;
      controller.abort();
    };
  }, [source, active, id]);
  return active && result?.source === source ? result : null;
}
