/**
 * The scroll area of the Diagram tab: a named, focusable region around one sized box that holds the drawing at the
 * chosen zoom. It takes any child that has a natural width and height (the drawing is the first user), so a picture
 * can use it later. The drawing keeps its own name (`role="img"`, the source) at every zoom; the wrapper gives it the
 * same colour tokens as in the chat, so a theme switch recolours it at once. No style reaches the drawing itself:
 * only the box gets its pixel size, through React's style object (allowed by the content security policy).
 * Depends on: useDiagramZoom. Called by: DiagramTab.
 */
import type { ReactElement, ReactNode, RefObject } from "react";
import type { Size } from "../../components/markdown/diagramSize";

/** The area's accessible name: how to move and zoom. */
export const AREA_LABEL = "Diagram, drag or use the arrow keys to move, plus and minus to zoom";

/** The area. `handlers` are the zoom hook's key, drag and cursor props; `size` is the box's pixel size (null: natural). */
export function DiagramArea({
  areaRef,
  boxRef,
  handlers,
  size,
  natural,
  label,
  children,
}: {
  areaRef: RefObject<HTMLDivElement | null>;
  boxRef: RefObject<HTMLDivElement | null>;
  handlers: Record<string, unknown>;
  size: Size | null;
  natural: Size;
  label: string;
  children: ReactNode;
}): ReactElement {
  const shown = size ?? natural;
  return (
    <div
      ref={areaRef}
      className="diagram-area"
      data-testid="diagram.area"
      role="region"
      tabIndex={0}
      aria-label={AREA_LABEL}
      {...handlers}
    >
      <div
        ref={boxRef}
        className="md-diagram diagram-box"
        style={{ width: shown.width, height: shown.height }}
      >
        <div role="img" aria-label={label}>
          {children}
        </div>
      </div>
    </div>
  );
}
