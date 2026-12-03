/**
 * The one mounted Diagram tab, as the `ui/diagram` route sees it: what it shows now and the same actions the
 * toolbar has. The route only reads and calls this; the window does the work. Nothing is registered while the tab is
 * not mounted, so a read of a closed tab changes nothing and an action on it is refused.
 * Depends on: nothing. Called by: DiagramTab (attaches), diagramRoute.
 */

/** What the tab is doing: nothing to show, drawing, could not draw, ready, or a picture is being made. */
export type DiagramStatus = "drawing" | "failed" | "ready" | "copying" | "saving";

/** The outcome of the last picture action. */
export interface DiagramResultInfo {
  action: "copyPicture" | "savePicture";
  ok: boolean;
  /** The sentence the tab showed for it. */
  message: string;
  /** The full path the picture was saved to. */
  path?: string;
}

/** What `ui/diagram` `state` reports about a mounted tab. */
export interface DiagramLiveState {
  status: DiagramStatus;
  natural: { width: number; height: number } | null;
  /** The zoom in percent (100 = full size). */
  zoom: number | null;
  /** Whether Fit is on. */
  fit: boolean | null;
  /** The status or error sentence on show, if any. */
  message: string | null;
  problem: boolean;
  lastResult: DiagramResultInfo | null;
}

/** The actions of a mounted tab. Each resolves when it has finished (a picture action: when the native call did). */
export interface DiagramLive {
  readonly sessionId: string | null;
  readonly source: string;
  read(): DiagramLiveState;
  zoomIn(): void;
  zoomOut(): void;
  fit(): void;
  fullSize(): void;
  copySource(): Promise<void>;
  copyPicture(): Promise<DiagramResultInfo | null | "busy">;
  /** Saves to `destination` through the core's Debug API route; opens no dialog. */
  savePicture(destination: string): Promise<DiagramResultInfo | null | "busy">;
}

let live: DiagramLive | null = null;

/** Makes `next` the tab the route reaches; returns the function that detaches it. */
export function attachLive(next: DiagramLive): () => void {
  live = next;
  return () => {
    if (live === next) live = null;
  };
}

/** The mounted tab, or null when none shows. */
export function currentLive(): DiagramLive | null {
  return live;
}
