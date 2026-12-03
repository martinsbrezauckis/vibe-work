/**
 * The zoom maths of the Diagram tab, pure and without a DOM: the Fit value, the limits, the step of a button or key,
 * the wheel's units and factor, and the scroll that keeps the point under the pointer in place. One drawing unit is one
 * pixel at 100 % (zoom 1). Depends on: components/markdown/diagramSize (Size). Called by: useDiagramZoom, tests.
 */
import type { Size } from "../../components/markdown/diagramSize";

/** The lowest zoom, unless Fit is lower (a 16000 unit drawing in a small panel fits at about 2 %). */
export const ZOOM_MIN = 0.1;
/** The highest zoom: 400 %. */
export const ZOOM_MAX = 4;
/** One press of a zoom button or key. */
export const ZOOM_STEP = 1.25;
/** A zoom within this of its limit counts as at the limit (float noise after repeated steps). */
const EPSILON = 1e-9;

/** Fit: the whole drawing inside the area (already without its padding), never larger than 100 %. 1 when not measured. */
export function fitScale(natural: Size, area: Size): number {
  if (!(area.width > 0) || !(area.height > 0)) return 1;
  return Math.min(1, area.width / natural.width, area.height / natural.height);
}

/** The lowest zoom a drawing may have: the smaller of 10 % and its Fit value. */
export function zoomFloor(fit: number): number {
  return Math.min(ZOOM_MIN, fit);
}

/** `zoom` kept between the floor and 400 %. */
export function clampZoom(zoom: number, fit: number): number {
  return Math.min(ZOOM_MAX, Math.max(zoomFloor(fit), zoom));
}

/** One button or key step in or out, stopping at the limits. */
export function stepZoom(zoom: number, direction: 1 | -1, fit: number): number {
  return clampZoom(direction === 1 ? zoom * ZOOM_STEP : zoom / ZOOM_STEP, fit);
}

/** False when Zoom in has nothing left to do. */
export function canZoomIn(zoom: number): boolean {
  return zoom < ZOOM_MAX - EPSILON;
}

/** False when Zoom out has nothing left to do. */
export function canZoomOut(zoom: number, fit: number): boolean {
  return zoom > zoomFloor(fit) + EPSILON;
}

/** The wheel's vertical movement in pixels: a line or a page delta is turned into pixels. */
export function wheelDelta(
  event: { deltaY: number; deltaMode: number },
  units: { line: number; page: number },
): number {
  return event.deltaMode === 1
    ? event.deltaY * units.line
    : event.deltaMode === 2
      ? event.deltaY * units.page
      : event.deltaY;
}

/** The zoom factor of one wheel event: exp(-delta x 0.002), within half to double. */
export function wheelFactor(deltaPixels: number): number {
  return Math.min(2, Math.max(0.5, Math.exp(-deltaPixels * 0.002)));
}

/** The drawing coordinate (in units) under `pointer` when the box starts at `boxStart` (the same screen axis) at `zoom`. */
export function unitAt(pointer: number, boxStart: number, zoom: number): number {
  return (pointer - boxStart) / zoom;
}

/**
 * How far the area must scroll, after the zoom changed to `zoom` and the box now starts at `boxStartAfter`, so that
 * `unit` is under `pointer` again. Add the result to scrollLeft (or scrollTop).
 */
export function scrollShift(
  unit: number,
  pointer: number,
  boxStartAfter: number,
  zoom: number,
): number {
  return boxStartAfter + unit * zoom - pointer;
}
