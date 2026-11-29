/**
 * The line above the text box while dictating: the timer, the live text (realtime), a note
 * (live text lost, the length limit, nothing heard) or the error, with Cancel. The microphone button (a square while
 * recording) is the one Stop, by pointer, keyboard (Enter, Space, the dictation shortcut) and screen reader. While
 * the OS asks for the microphone (a first use on macOS) it says so, with Cancel and no time limit.
 * Depends on: AppContext, the voice hooks, the announcer. Called by: Composer.
 * Invariants: render only; shown for the session that dictates; the live text is plain text (React
 * escapes it), never Markdown. The strip is not a live region: a note or an error is said once by the app's
 * announcer after the microphone closed.
 */
import { Button } from "../../components/Controls";
import { type ReactElement, useEffect } from "react";
import { announce } from "../../state/announcer";

import { useApp } from "../shell/AppContext";
import { clock, useDictation } from "./hooks";
import { proxyNote } from "./proxyNote";

/** The strip for `sessionId`, or nothing. */
export function DictationStrip({ sessionId }: { sessionId: string }): ReactElement | null {
  const voice = useApp().voice;
  const phase = useDictation((s) => s.phase);
  const owner = useDictation((s) => s.sessionId);
  const seconds = useDictation((s) => s.seconds);
  const max = useDictation((s) => s.maxSeconds);
  const partial = useDictation((s) => s.partial);
  const mode = useDictation((s) => s.mode);
  const note = useDictation((s) => s.note);
  const error = useDictation((s) => s.error);
  const permissionWait = useDictation((s) => s.permissionWait);
  const idle = phase !== "starting" && phase !== "recording" && phase !== "transcribing";
  const shownNote = proxyNote(note, "dictation", phase === "recording");
  const shownError = proxyNote(error, "dictation", false);
  // Said once, after the microphone closed: the note or the error. Never the clock or the live words (re-read every
  // second), and nothing while recording (the screen reader's voice would be heard by the microphone).
  const said = idle ? (shownError ?? shownNote ?? "") : "";
  useEffect(() => {
    if (said !== "") announce(said, { assertive: error !== null });
  }, [said, error]);
  if (voice === null) return null;
  const { dictation } = voice;
  const live = phase === "starting" || phase === "recording" || phase === "transcribing";
  if (!live && note === null && error === null) return null;
  if (live && owner !== sessionId) return null;
  return (
    <div className={`dictation dictation-${phase}`} data-testid="dictation-strip">
      {phase === "recording" ? <span className="rec-dot" aria-hidden="true" /> : null}
      <span className="mono dictation-time">
        {phase === "recording" ? `${clock(seconds)} / ${clock(max)}` : null}
      </span>
      <span className="dictation-text">
        {phase === "starting"
          ? permissionWait
            ? "Waiting for microphone permission…"
            : "Starting the microphone…"
          : phase === "transcribing"
            ? partial === ""
              ? "Making the text…"
              : partial
            : phase === "recording"
              ? partial === ""
                ? mode === "batch"
                  ? "Listening. The text comes when you stop."
                  : "Listening…"
                : partial
              : (shownError ?? shownNote)}
      </span>
      {live && note === "Vibe Work could not reach the proxy." ? (
        <span className="dictation-note">{shownNote}</span>
      ) : null}
      {phase === "recording" || phase === "starting" ? (
        <Button
          data-testid="voice.dictation-strip-cancel"
          type="button"
          appearance="compact"
          title="Cancel dictation (Escape)"
          aria-label="Cancel dictation (Escape)"
          onClick={() => {
            dictation.cancel();
          }}
        >
          Cancel
        </Button>
      ) : null}
      {!live ? (
        <Button
          data-testid="voice.dictation-strip-dismiss"
          type="button"
          appearance="compact"
          aria-label="Dismiss dictation notice"
          title="Dismiss dictation notice"
          onClick={() => {
            dictation.dismiss();
          }}
        >
          OK
        </Button>
      ) : null}
    </div>
  );
}
