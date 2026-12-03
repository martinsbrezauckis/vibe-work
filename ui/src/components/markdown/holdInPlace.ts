/**
 * Keeps a clicked button where the pointer is while the row around it changes size. Fit and Full size change a diagram's
 * height; in a chat that follows its end the list then moves (it measures the changed row and scrolls to the end), and the
 * button would slide away from the pointer. After the click this puts the button back by scrolling the list, frame by
 * frame, until the list has been still for a moment or the person scrolls: for that click only, the list's own follow
 * rules are untouched. Depends on: the DOM. Called by: MermaidBlock.
 */

/** Frames the list must be still before the hold ends (about a third of a second), and the longest hold (about 1.5 s). */
const STILL_FRAMES = 20;
const MAX_FRAMES = 90;

/** The nearest ancestor that scrolls up and down, or null. */
function scrollParent(element: HTMLElement): HTMLElement | null {
  for (let node = element.parentElement; node !== null; node = node.parentElement) {
    const overflow = getComputedStyle(node).overflowY;
    if ((overflow === "auto" || overflow === "scroll") && node.scrollHeight > node.clientHeight)
      return node;
  }
  return null;
}

/** For the next moments, scrolls the nearest scrolling ancestor so `element` stays at the height it has now. */
export function holdInPlace(element: HTMLElement): void {
  const scroller = scrollParent(element);
  if (scroller === null) return;
  const top = element.getBoundingClientRect().top;
  let frames = 0;
  let still = 0;
  let live = true;
  // A person who starts to scroll or press a key takes over at once.
  const events = ["wheel", "keydown", "pointerdown", "touchstart"] as const;
  const stop = (): void => {
    live = false;
    for (const name of events) scroller.removeEventListener(name, stop);
  };
  for (const name of events) scroller.addEventListener(name, stop, { passive: true });
  const step = (): void => {
    if (!live) return;
    if (!element.isConnected || ++frames > MAX_FRAMES) {
      stop();
      return;
    }
    const drift = element.getBoundingClientRect().top - top;
    if (Math.abs(drift) > 0.5) {
      scroller.scrollTop += drift;
      still = 0;
    } else if (++still >= STILL_FRAMES) {
      stop();
      return;
    }
    requestAnimationFrame(step);
  };
  requestAnimationFrame(step);
}
