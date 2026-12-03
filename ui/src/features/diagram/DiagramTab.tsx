/**
 * The Diagram tab: the diagram this chat opened with Open larger, in the side panel beside the chat. One toolbar (Zoom
 * out, the zoom value, Zoom in, Fit, Full size, Copy picture, Save picture…, Copy source), then the drawing area. It opens
 * in Fit. A picture is a PNG of the same filtered drawing in the colours shown (`makeDiagramPicture`); the clipboard
 * write and the save dialog are the app's native ones, and the page never names a file path. The tab keeps its own copy
 * of the source (`diagramStore`), so it still shows its diagram after the message scrolls away.
 * Depends on: useDiagram (the drawing), useDiagramZoom, DiagramArea, nativePicture, diagramStore, live (the route).
 * Called by: register.tsx (the panel tab body, loaded on demand).
 * Invariants: no raw SVG or HTML in the page; while one picture action runs both picture buttons are disabled and zoom
 * and move still work; a failed drawing shows the chat's own error block and code, and no toolbar.
 */
import { type ReactElement, useEffect, useMemo, useRef, useState } from "react";
import { Button } from "../../components/Controls";
import { CopyButton } from "../../components/CopyButton";
import { DiagramFailure } from "../../components/markdown/MermaidBlock";
import { useDiagram } from "../../components/markdown/useDiagram";
import { toCallError } from "../../protocol/client/types";
import { useStore } from "../../state/createStore";
import { TEXT } from "../../vocabulary";
import { writeClipboard } from "../../state/clipboard";
import { diagramStore } from "../../state/diagramStore";
import { useApp } from "../shell/AppContext";
import { useShellState } from "../shell/hooks";
import { DiagramArea } from "./DiagramArea";
import { type DiagramResultInfo, type DiagramStatus, attachLive } from "./live";
import { type PictureNative, pictureNative } from "./nativePicture";
import { useDiagramZoom } from "./useDiagramZoom";

const MADE = "The picture could not be made. Nothing was copied or saved; copy the source instead.";
const NOT_COPIED =
  "The picture could not be copied. The clipboard may have changed; use Save picture instead.";
const VERY_LARGE = "This diagram is very large, so the picture is smaller than full size.";

interface Note {
  text: string;
  problem: boolean;
}

/** The tab body: this chat's opened diagram, or the sentence that says how to open one. */
export function DiagramTab(): ReactElement {
  const app = useApp();
  const native = useMemo(() => pictureNative(app), [app]);
  const sessionId = useShellState((s) => s.selected);
  const source = useStore(diagramStore.store, (s) =>
    sessionId === null ? null : (s.sources[sessionId] ?? null),
  );
  if (source === null)
    return <div className="empty">Choose Open larger on a diagram in the chat.</div>;
  // A different chat or a replaced diagram starts again in Fit.
  return (
    <DiagramPanel
      key={`${sessionId ?? ""}\u0000${source}`}
      sessionId={sessionId}
      source={source}
      native={native}
    />
  );
}

/**
 * The toolbar and drawing area of one opened diagram. `native` is the picture side (null: the two picture buttons are
 * left out, as in an app without the native calls).
 */
export function DiagramPanel({
  source,
  native,
  sessionId = null,
}: {
  source: string;
  native: PictureNative | null;
  sessionId?: string | null;
}): ReactElement {
  const current = useDiagram(source, true);
  const natural = current?.natural ?? null;
  const drawn = current !== null && current.drawing !== null && natural !== null;
  const view = useDiagramZoom(drawn ? natural : null);
  const { areaRef, boxRef } = view;
  const [busy, setBusy] = useState<"copying" | "saving" | null>(null);
  const [note, setNote] = useState<Note | null>(null);
  const [last, setLast] = useState<DiagramResultInfo | null>(null);
  const running = useRef(false);

  /** A picture of the drawing in the colours it shows now; null (with the sentence shown) when none can be made. */
  const makePicture = async (): Promise<{ png: string; scale: number } | null> => {
    const wrapper = boxRef.current;
    if (wrapper === null || current === null) return null;
    try {
      const maker = await import("../../components/markdown/diagramPicture");
      return await maker.makeDiagramPicture(current.svg, wrapper);
    } catch {
      return null;
    }
  };

  /** Runs one picture action: busy text, then a status line or an error line. Never two at once. */
  const picture = async (
    action: DiagramResultInfo["action"],
    send: (png: string) => Promise<string | null>,
    failure: (thrown: unknown) => string,
    done: (path: string | null) => string,
  ): Promise<DiagramResultInfo | null | "busy"> => {
    if (running.current) return "busy";
    if (!drawn) return null;
    running.current = true;
    setBusy(action === "copyPicture" ? "copying" : "saving");
    try {
      const made = await makePicture();
      if (made === null) {
        setNote({ text: MADE, problem: true });
        const result: DiagramResultInfo = { action, ok: false, message: MADE };
        setLast(result);
        return result;
      }
      try {
        const path = await send(made.png);
        // Cancel in the save dialog changes nothing and shows nothing.
        if (path === null && action === "savePicture") return null;
        const text = `${done(path)}${made.scale < 1 ? ` ${VERY_LARGE}` : ""}`;
        setNote({ text, problem: false });
        const result: DiagramResultInfo = {
          action,
          ok: true,
          message: text,
          ...(action === "savePicture" && path !== null ? { path } : {}),
        };
        setLast(result);
        return result;
      } catch (thrown) {
        const text = failure(thrown);
        setNote({ text, problem: true });
        const result: DiagramResultInfo = { action, ok: false, message: text };
        setLast(result);
        return result;
      }
    } finally {
      running.current = false;
      setBusy(null);
    }
  };
  const reason = (thrown: unknown): string =>
    toCallError(thrown).error.message.replace(/[.\s]+$/, "");
  const copyPicture = (): Promise<DiagramResultInfo | null | "busy"> =>
    picture(
      "copyPicture",
      async (png) => {
        await native?.copyPicture(png);
        return "";
      },
      () => NOT_COPIED,
      () => "Picture copied.",
    );
  const savePictureAs = (destination: string | null): Promise<DiagramResultInfo | null | "busy"> =>
    picture(
      "savePicture",
      (png) =>
        native === null
          ? Promise.resolve(null)
          : destination === null
            ? native.savePicture(png)
            : native.savePictureTo(png, destination),
      (thrown) =>
        `The picture could not be saved: ${reason(thrown)}. Choose another folder and try again.`,
      (path) => `Picture saved as ${path ?? ""}.`,
    );

  // The Debug API reads and drives the tab through this, never a second copy of the state.
  const status: DiagramStatus =
    current === null ? "drawing" : !drawn ? "failed" : (busy ?? "ready");
  const now = useRef({ status, natural, view, note, last, copyPicture, savePictureAs });
  useEffect(() => {
    now.current = { status, natural, view, note, last, copyPicture, savePictureAs };
  });
  useEffect(
    () =>
      attachLive({
        sessionId,
        source,
        read: () => ({
          status: now.current.status,
          natural: now.current.natural,
          zoom: drawn ? now.current.view.percent : null,
          fit: drawn ? now.current.view.fitting : null,
          message: now.current.note?.text ?? null,
          problem: now.current.note?.problem ?? false,
          lastResult: now.current.last,
        }),
        zoomIn: () => {
          now.current.view.zoomIn();
        },
        zoomOut: () => {
          now.current.view.zoomOut();
        },
        fit: () => {
          now.current.view.fit();
        },
        fullSize: () => {
          now.current.view.fullSize();
        },
        copySource: () => writeClipboard(source),
        copyPicture: () => now.current.copyPicture(),
        savePicture: (destination) => now.current.savePictureAs(destination),
      }),
    [drawn, sessionId, source],
  );

  if (current !== null && !drawn)
    return (
      <div className="diagram-tab">
        <div className="diagram-failed">
          <DiagramFailure source={source} reason={current.reason} />
        </div>
      </div>
    );
  const off = !drawn;
  const pictureOff = off || busy !== null;
  return (
    <div className="diagram-tab">
      <div className="diagram-bar">
        <div className="diagram-group">
          <Button
            data-testid="diagram.zoom-out"
            appearance="compact"
            aria-label="Zoom out"
            title="Zoom out"
            disabled={off || !view.canZoomOut}
            onClick={view.zoomOut}
          >
            -
          </Button>
          <span className="diagram-zoom" role="status" data-testid="diagram.zoom">
            {off ? "" : `${String(view.percent)}%`}
          </span>
          <Button
            data-testid="diagram.zoom-in"
            appearance="compact"
            aria-label="Zoom in"
            title="Zoom in"
            disabled={off || !view.canZoomIn}
            onClick={view.zoomIn}
          >
            +
          </Button>
          <Button
            data-testid="diagram.fit"
            appearance="compact"
            aria-pressed={!off && view.fitting}
            aria-label="Fit the diagram"
            title="Fit the diagram"
            disabled={off}
            onClick={view.fit}
          >
            Fit
          </Button>
          <Button
            data-testid="diagram.full-size"
            appearance="compact"
            aria-pressed={!off && !view.fitting && view.zoom === 1}
            title="Show the diagram at full size"
            disabled={off}
            onClick={view.fullSize}
          >
            Full size
          </Button>
        </div>
        <div className="diagram-group diagram-group-end">
          {native === null ? null : (
            <>
              <Button
                data-testid="diagram.copy-picture"
                appearance="compact"
                disabled={pictureOff}
                onClick={() => {
                  void copyPicture();
                }}
              >
                {busy === "copying" ? "Copying…" : "Copy picture"}
              </Button>
              <Button
                data-testid="diagram.save-picture"
                appearance="compact"
                disabled={pictureOff}
                onClick={() => {
                  void savePictureAs(null);
                }}
              >
                {busy === "saving" ? TEXT.queueEditSaving : "Save picture…"}
              </Button>
            </>
          )}
          <CopyButton testId="diagram.copy-source" text={source} label="Copy source" />
        </div>
      </div>
      {off ? (
        <p className="key-line" role="status">
          Drawing the diagram…
        </p>
      ) : note === null ? null : note.problem ? (
        <p className="key-problem" role="alert">
          {note.text}
        </p>
      ) : (
        <p className="key-line" role="status">
          {note.text}
        </p>
      )}
      {drawn ? (
        <DiagramArea
          areaRef={areaRef}
          boxRef={boxRef}
          handlers={view.areaProps}
          size={view.size}
          natural={natural}
          label={source}
        >
          {current.drawing}
        </DiagramArea>
      ) : null}
    </div>
  );
}
