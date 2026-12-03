/**
 * Zoom and move for the Diagram tab, on layout size and native scrolling (never a CSS transform): the area is an
 * overflow box, the drawing sits in one sized box of (natural width x zoom) by (natural height x zoom), so the browser
 * keeps real scroll bars, keyboard scrolling and sharp vectors at every zoom.
 * Fit is min(1, area / drawing) after the area's padding and is kept while the panel is resized or maximized; any
 * zoom turns it off. The wheel (and a pinch, which arrives as a wheel event with ctrlKey) zooms at the pointer; a drag
 * with the main mouse button or a pen moves the view; + = - 0 1 work only while the area has focus. The point under the
 * pointer (the centre of the area for a button or key) stays where it is. Zoom and position are not remembered.
 * Depends on: zoom.ts, components/markdown/diagramSize. Called by: DiagramTab, DiagramArea.
 */
import {
  type KeyboardEvent as ReactKeyboardEvent,
  type PointerEvent as ReactPointerEvent,
  useCallback,
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
} from "react";
import { flushSync } from "react-dom";
import type { Size } from "../../components/markdown/diagramSize";
import {
  canZoomIn,
  canZoomOut,
  clampZoom,
  fitScale,
  scrollShift,
  stepZoom,
  unitAt,
  wheelDelta,
  wheelFactor,
} from "./zoom";

interface View {
  zoom: number;
  fit: boolean;
}

/** The zoom state and handlers for a drawing of `natural` size. */
export function useDiagramZoom(natural: Size | null) {
  const areaRef = useRef<HTMLDivElement>(null);
  const boxRef = useRef<HTMLDivElement>(null);
  const [view, setView] = useState<View>({ zoom: 1, fit: true });
  const [fitValue, setFitValue] = useState(1);
  const [inner, setInner] = useState<Size>({ width: 0, height: 0 });
  const [dragging, setDragging] = useState(false);
  // The newest values for the native listeners and observers, which outlive a render.
  const latest = useRef({ view, fitValue, natural });
  useLayoutEffect(() => {
    latest.current = { view, fitValue, natural };
  });
  const drag = useRef<{ x: number; y: number; left: number; top: number; id: number } | null>(null);

  const measure = useCallback((): Size => {
    const element = areaRef.current;
    if (element === null) return { width: 0, height: 0 };
    const style = getComputedStyle(element);
    const padX = (parseFloat(style.paddingLeft) || 0) + (parseFloat(style.paddingRight) || 0);
    const padY = (parseFloat(style.paddingTop) || 0) + (parseFloat(style.paddingBottom) || 0);
    // The border box, not the client box: Fit shows everything, so it needs no scroll bar, and a bar that appears at a
    // larger zoom must not change the Fit value.
    return { width: element.offsetWidth - padX, height: element.offsetHeight - padY };
  }, []);

  // Fit before the first paint, and again whenever the area changes size (a panel resize, Maximize, Restore).
  useLayoutEffect(() => {
    const element = areaRef.current;
    if (element === null || natural === null) return;
    const refit = (): void => {
      const size = measure();
      const next = fitScale(natural, size);
      setInner(size);
      setFitValue(next);
      setView((now) => (now.fit && now.zoom !== next ? { zoom: next, fit: true } : now));
    };
    refit();
    if (typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver(refit);
    observer.observe(element);
    return () => {
      observer.disconnect();
    };
  }, [natural, measure]);

  /** Zooms to `target` (kept within the limits) keeping the point under `pointer` (default: the area's centre) fixed. */
  const zoomTo = useCallback((target: number, pointer?: { x: number; y: number }): void => {
    const element = areaRef.current;
    const sized = boxRef.current;
    const { view: now, fitValue: fit } = latest.current;
    const next = clampZoom(target, fit);
    if (next === now.zoom && !now.fit) return;
    if (element === null || sized === null) {
      setView({ zoom: next, fit: false });
      return;
    }
    const rect = element.getBoundingClientRect();
    const at = pointer ?? {
      x: rect.left + element.clientWidth / 2,
      y: rect.top + element.clientHeight / 2,
    };
    const before = sized.getBoundingClientRect();
    const ux = unitAt(at.x, before.left, now.zoom);
    const uy = unitAt(at.y, before.top, now.zoom);
    flushSync(() => {
      setView({ zoom: next, fit: false });
    });
    const after = sized.getBoundingClientRect();
    element.scrollLeft += scrollShift(ux, at.x, after.left, next);
    element.scrollTop += scrollShift(uy, at.y, after.top, next);
  }, []);

  const fit = useCallback((): void => {
    const element = areaRef.current;
    const { fitValue: value } = latest.current;
    flushSync(() => {
      setView({ zoom: value, fit: true });
    });
    if (element !== null) {
      element.scrollLeft = 0;
      element.scrollTop = 0;
    }
  }, []);
  const fullSize = useCallback((): void => {
    zoomTo(1);
  }, [zoomTo]);
  const zoomIn = useCallback((): void => {
    const { view: now, fitValue: value } = latest.current;
    zoomTo(stepZoom(now.zoom, 1, value));
  }, [zoomTo]);
  const zoomOut = useCallback((): void => {
    const { view: now, fitValue: value } = latest.current;
    zoomTo(stepZoom(now.zoom, -1, value));
  }, [zoomTo]);

  // The wheel zooms here and only here. It must be a non-passive native listener to stop the chat or the window from
  // scrolling or zooming; Shift alone keeps its sideways scroll.
  useEffect(() => {
    const element = areaRef.current;
    if (element === null) return;
    const onWheel = (event: WheelEvent): void => {
      if ((event.shiftKey && !event.ctrlKey) || event.deltaY === 0) return;
      event.preventDefault();
      const line = parseFloat(getComputedStyle(element).lineHeight) || 16;
      const delta = wheelDelta(event, { line, page: element.clientHeight });
      zoomTo(latest.current.view.zoom * wheelFactor(delta), {
        x: event.clientX,
        y: event.clientY,
      });
    };
    element.addEventListener("wheel", onWheel, { passive: false });
    return () => {
      element.removeEventListener("wheel", onWheel);
    };
    // The area exists exactly while the drawing has a size.
  }, [zoomTo, natural]);

  const onKeyDown = (event: ReactKeyboardEvent<HTMLElement>): void => {
    if (event.ctrlKey || event.metaKey || event.altKey) return;
    const act =
      event.key === "+" || event.key === "="
        ? zoomIn
        : event.key === "-"
          ? zoomOut
          : event.key === "0"
            ? fit
            : event.key === "1"
              ? fullSize
              : null;
    if (act === null) return;
    event.preventDefault();
    event.stopPropagation();
    act();
  };

  const onPointerDown = (event: ReactPointerEvent<HTMLElement>): void => {
    const element = areaRef.current;
    if (element === null || event.button !== 0 || event.pointerType === "touch") return;
    // A press on a scroll bar belongs to the scroll bar.
    const rect = element.getBoundingClientRect();
    if (
      event.clientX >= rect.left + element.clientWidth ||
      event.clientY >= rect.top + element.clientHeight
    )
      return;
    drag.current = {
      x: event.clientX,
      y: event.clientY,
      left: element.scrollLeft,
      top: element.scrollTop,
      id: event.pointerId,
    };
    element.setPointerCapture(event.pointerId);
    setDragging(true);
  };
  const onPointerMove = (event: ReactPointerEvent<HTMLElement>): void => {
    const start = drag.current;
    const element = areaRef.current;
    if (start === null || element === null || start.id !== event.pointerId) return;
    element.scrollLeft = start.left - (event.clientX - start.x);
    element.scrollTop = start.top - (event.clientY - start.y);
  };
  const stopDrag = (event: ReactPointerEvent<HTMLElement>): void => {
    if (drag.current?.id !== event.pointerId) return;
    drag.current = null;
    setDragging(false);
  };

  const size =
    natural === null
      ? null
      : { width: natural.width * view.zoom, height: natural.height * view.zoom };
  const canPan = size !== null && (size.width > inner.width + 1 || size.height > inner.height + 1);
  return {
    areaRef,
    boxRef,
    zoom: view.zoom,
    fitting: view.fit,
    fitValue,
    size,
    percent: Math.round(view.zoom * 100),
    canZoomIn: canZoomIn(view.zoom),
    canZoomOut: canZoomOut(view.zoom, fitValue),
    zoomIn,
    zoomOut,
    fit,
    fullSize,
    /** Props for the scroll area: keys, drag and the cursor. */
    areaProps: {
      onKeyDown,
      onPointerDown,
      onPointerMove,
      onPointerUp: stopDrag,
      onPointerCancel: stopDrag,
      onLostPointerCapture: stopDrag,
      "data-pan": dragging ? "dragging" : canPan ? "ready" : "none",
    },
  };
}
