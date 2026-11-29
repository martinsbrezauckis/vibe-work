/** Inline loop edit. Drafts live in the composer store so chat changes and list refreshes keep them. */
import { useEffect, useRef, useState, type ReactElement } from "react";
import { Button } from "../../components/Controls";
import { TEXT, wording } from "../../vocabulary";
import { useApp } from "../shell/AppContext";
import { useComposerState } from "./hooks";
import { INTERVAL } from "./model/loopArgs";
import { shortPrompt } from "./model/loops";

/** Largest exact interval accepted by Vibe. */
export function intervalWord(seconds: number): string {
  for (const [unit, size] of [
    ["d", 86400],
    ["h", 3600],
    ["m", 60],
    ["s", 1],
  ] as const) {
    if (seconds % size === 0) return `${String(seconds / size)}${unit}`;
  }
  return `${String(seconds)}s`;
}

/** One chat's edit, including a snapshot if Vibe removes the loop. */
export function LoopEdit({
  sessionId,
  close,
}: {
  sessionId: string;
  close: (id: string) => void;
}): ReactElement | null {
  const { composer } = useApp();
  const edit = useComposerState((s) => s.loopEdits[sessionId]);
  const rows = useComposerState((s) => s.loops[sessionId]);
  const [problem, setProblem] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);
  const promptRef = useRef<HTMLTextAreaElement>(null);
  useEffect(() => {
    const node = promptRef.current;
    if (node === null) return;
    node.focus();
    node.setSelectionRange(node.value.length, node.value.length);
  }, []);
  useEffect(() => {
    const node = promptRef.current;
    if (node === null) return;
    node.style.height = "auto";
    node.style.height = `${String(node.scrollHeight)}px`;
  }, [edit?.prompt]);
  if (edit === undefined) return null;
  const exists = rows?.some((row) => row.id === edit.row.id) === true;
  const cancel = (): void => {
    if (!saving) close(edit.row.id);
  };
  const save = async (): Promise<void> => {
    if (saving || !exists || edit.prompt.trim() === "" || edit.interval.trim() === "") return;
    const word = edit.interval.trim();
    if (!INTERVAL.test(word)) {
      setProblem(TEXT.loopIntervalShape);
      return;
    }
    const number = Number(word.slice(0, -1));
    const unit = word.slice(-1).toLowerCase();
    const factor = unit === "d" ? 86400 : unit === "h" ? 3600 : unit === "m" ? 60 : 1;
    if (number * factor < 30) {
      setProblem(TEXT.loopIntervalMinimum);
      return;
    }
    setProblem(null);
    setSaving(true);
    const error = await composer.actions?.updateLoop(sessionId, edit.row, edit.prompt, word);
    setSaving(false);
    if (error === null) close(edit.row.id);
    else setProblem(error ?? TEXT.loopSaveFailed);
  };
  return (
    <div
      className="loop-edit"
      data-testid="composer.loop-edit"
      data-item-id={edit.row.id}
      role="group"
      aria-label={wording(TEXT.loopEditGroup, { prompt: shortPrompt(edit.row.prompt, 40) })}
      onKeyDown={(event) => {
        if (!event.nativeEvent.isComposing && event.key === "Escape") {
          event.preventDefault();
          cancel();
        }
      }}
    >
      <div className="loop-edit-fields">
        <div className="key-field">
          <label htmlFor={`loop-prompt-${sessionId}`}>{TEXT.loopWhatToRepeat}</label>
          <div className="key-field-row">
            <textarea
              id={`loop-prompt-${sessionId}`}
              data-testid="composer.loop-edit-prompt"
              data-item-id={edit.row.id}
              ref={promptRef}
              rows={2}
              value={edit.prompt}
              readOnly={saving}
              onChange={(event) => {
                composer.setLoopEdit(sessionId, { ...edit, prompt: event.currentTarget.value });
              }}
              onKeyDown={(event) => {
                if (!event.nativeEvent.isComposing && event.key === "Enter" && !event.shiftKey) {
                  event.preventDefault();
                  void save();
                }
              }}
            />
          </div>
        </div>
        <div className="key-field">
          <label htmlFor={`loop-interval-${sessionId}`}>{TEXT.loopRepeatsEvery}</label>
          <div className="key-field-row">
            <input
              id={`loop-interval-${sessionId}`}
              data-testid="composer.loop-edit-interval"
              data-item-id={edit.row.id}
              value={edit.interval}
              readOnly={saving}
              aria-invalid={
                problem === TEXT.loopIntervalShape || problem === TEXT.loopIntervalMinimum
              }
              aria-describedby={`loop-hint-${sessionId}`}
              onChange={(event) => {
                composer.setLoopEdit(sessionId, { ...edit, interval: event.currentTarget.value });
              }}
              onKeyDown={(event) => {
                if (!event.nativeEvent.isComposing && event.key === "Enter") {
                  event.preventDefault();
                  void save();
                }
              }}
            />
          </div>
          <p className="key-field-hint" id={`loop-hint-${sessionId}`}>
            {TEXT.loopIntervalHint}
          </p>
        </div>
      </div>
      {!exists ? (
        <p className="key-problem" role="alert">
          {TEXT.loopGone}
        </p>
      ) : problem === null ? null : (
        <p className="key-problem" role="alert">
          {problem}
        </p>
      )}
      <div className="loop-edit-actions">
        <Button
          data-testid="composer.loop-edit-save"
          data-item-id={edit.row.id}
          appearance="compact"
          disabled={saving || !exists || edit.prompt.trim() === "" || edit.interval.trim() === ""}
          onClick={() => void save()}
        >
          Save
        </Button>
        <Button
          data-testid="composer.loop-edit-cancel"
          data-item-id={edit.row.id}
          appearance="compact"
          disabled={saving}
          onClick={cancel}
        >
          Cancel
        </Button>
      </div>
    </div>
  );
}
