/**
 * Lazy Mermaid fence presentation. Uses passive XML conversion and source-based CopyButton; failures stay code.
 * A finished drawing has Fit, Full size and Open larger beside Copy: Fit and Full size only while the drawing is larger
 * than its area (natural size against the area, never the shown size, so the buttons cannot come and go in a loop),
 * Open larger only where the surrounding chat offers a larger view. While a message streams the block stays plain code.
 */
import { type ReactElement, useEffect, useRef, useState } from "react";
import { CodeBlock } from "./CodeBlock";
import { CopyButton } from "../CopyButton";
import { holdInPlace } from "./holdInPlace";
import { Button } from "../Controls";
import { useDiagram } from "./useDiagram";
import { type DiagramSize, rememberSizeChoice, sizeChoice, useDiagramOpener } from "./diagramView";

const scrollLabel = {
  x: "Diagram, scroll sideways to see all",
  y: "Diagram, scroll up and down to see all",
  both: "Diagram, scroll to see all",
} as const;

/** What the last measurement of the drawing area found. */
interface Metrics {
  scrolls: "x" | "y" | "both" | null;
  /** The drawing at its own size is wider or taller than the area (for the height: its CSS limit). */
  larger: boolean;
}

/** The sentence and the source of a drawing that could not be made (also shown in the Diagram tab). */
export function DiagramFailure({
  source,
  reason,
  streaming = false,
}: {
  source: string;
  reason: string | null;
  streaming?: boolean;
}): ReactElement {
  return (
    <>
      {/* The reason comes first: a refused diagram can have a very long source below it. */}
      <p className="md-render-error">
        <span>Could not draw this diagram.</span> {reason}
        {reason === null ? "" : " "}
        Ask the agent to correct it, or copy the source below.
      </p>
      <CodeBlock code={source} fence="mermaid" streaming={streaming} />
    </>
  );
}

/** Draw a finished fence; incomplete streaming source stays cheap and copyable. */
export function MermaidBlock({
  source,
  streaming,
}: {
  source: string;
  streaming: boolean;
}): ReactElement {
  const current = useDiagram(source, !streaming);
  const open = useDiagramOpener();
  const [metrics, setMetrics] = useState<Metrics>({ scrolls: null, larger: false });
  // The size the person picked for this source; a block reused for another source starts from that one's choice.
  const [pick, setPick] = useState<{ source: string; size: DiagramSize } | null>(null);
  const size = pick?.source === source ? pick.size : sizeChoice(source);
  const scroller = useRef<HTMLDivElement>(null);
  const drawing = current?.drawing ?? null;
  const drawn = drawing !== null;
  const natural = current?.natural ?? null;
  // The area is a keyboard stop only while something is hidden beyond its edge.
  useEffect(() => {
    const area = scroller.current;
    if (!drawn || !area) return;
    const measure = (): void => {
      const across = area.scrollWidth > area.clientWidth + 1;
      const down = area.scrollHeight > area.clientHeight + 1;
      const style = getComputedStyle(area);
      const padX = (parseFloat(style.paddingLeft) || 0) + (parseFloat(style.paddingRight) || 0);
      const padY = (parseFloat(style.paddingTop) || 0) + (parseFloat(style.paddingBottom) || 0);
      const limit = parseFloat(style.maxHeight);
      const next: Metrics = {
        scrolls: across && down ? "both" : across ? "x" : down ? "y" : null,
        larger:
          natural !== null &&
          area.offsetWidth > 0 &&
          (natural.width > area.offsetWidth - padX + 1 ||
            (Number.isFinite(limit) && natural.height > limit - padY + 1)),
      };
      setMetrics((now) =>
        now.scrolls === next.scrolls && now.larger === next.larger ? now : next,
      );
    };
    measure();
    if (typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver(measure);
    observer.observe(area);
    return () => {
      observer.disconnect();
    };
  }, [drawn, drawing, current?.floor, natural, size]);
  if (!current?.drawing)
    return current === null ? (
      <CodeBlock code={source} fence="mermaid" streaming={streaming} />
    ) : (
      <DiagramFailure source={source} reason={current.reason} streaming={streaming} />
    );
  const choose = (next: DiagramSize, button: HTMLElement): void => {
    // The row changes height: keep the button under the pointer while the list settles (this click only).
    holdInPlace(button);
    setPick({ source, size: next });
    rememberSizeChoice(source, next);
  };
  // "Fit" reads as pressed when today's automatic size already shows the whole drawing.
  const fitPressed = size === "fit" || (size === "auto" && metrics.scrolls === null);
  return (
    <div className={`md-code md-diagram ${current.floor ?? ""}`.trim()} data-size={size}>
      <div className="md-code-bar">
        <span>mermaid</span>
        <span className="md-diagram-tools">
          {natural !== null && metrics.larger ? (
            <>
              <Button
                data-testid="shared.diagram-fit"
                appearance="compact"
                aria-pressed={fitPressed}
                aria-label="Fit the diagram"
                title="Fit the diagram"
                onClick={(event) => {
                  if (!fitPressed) choose("fit", event.currentTarget);
                }}
              >
                Fit
              </Button>
              <Button
                data-testid="shared.diagram-full-size"
                appearance="compact"
                aria-pressed={size === "full"}
                title="Show the diagram at full size"
                onClick={(event) => {
                  if (size !== "full") choose("full", event.currentTarget);
                }}
              >
                Full size
              </Button>
            </>
          ) : null}
          {open !== null && natural !== null ? (
            <Button
              data-testid="shared.diagram-open-larger"
              appearance="compact"
              title="Open the diagram larger"
              onClick={() => {
                open(source);
              }}
            >
              Open larger
            </Button>
          ) : null}
          <CopyButton testId="shared.diagram-copy" text={source} label="Copy diagram source" />
        </span>
      </div>
      <div
        ref={scroller}
        className="md-diagram-drawing"
        {...(metrics.scrolls
          ? { role: "region", tabIndex: 0, "aria-label": scrollLabel[metrics.scrolls] }
          : {})}
      >
        <div role="img" aria-label={source}>
          {current.drawing}
        </div>
      </div>
    </div>
  );
}
