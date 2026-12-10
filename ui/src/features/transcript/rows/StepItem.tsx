/**
 * One effect step inside a steps group (`.step`): a header button with Vibe's verb and target
 * (`Reading` `hello.txt`, settled `Read` `1 line from hello.txt`) and the expandable body.
 * The status class, name, target and expandable output use labels from Vibe's display fields and status from Vibe's state enum (not
 * guessed from free text), body per kind (`StepBody`).
 * Adapted from ShellX.
 * A finished Chrome Control step also shows its outcome line under the header (`model/chromeOutcome.ts`); a background
 * command that could not start shows "Could not start: <reason>" there while the step is closed (`model/startFailure.ts`).
 * Depends on: model/entries, model/chromeOutcome, StepBody, Time, the transcript store. Called by: StepsGroup.
 * Invariants: memoised on the entry object (a patch to another step does not re-render this one); the
 * open state lives in the store (`step:<entry id>`).
 */
import { type ReactElement, memo } from "react";
import { Walker } from "../../../components/Walker";
import { effectPluginAttribution } from "../../../state/pluginText";

import { useApp } from "../../shell/AppContext";
import { useTranscriptUi } from "../hooks";
import { chromeOutcome, chromeStepLabel, headlessPluginRefusal } from "../model/chromeOutcome";
import { type Obj, detailOf, effectView, entryId } from "../model/entries";
import { startFailureLine } from "../model/startFailure";
import { VideoFrames } from "./VideoFrames";
import { videoView } from "../model/video";
import { StepBody } from "./StepBody";
import { formatElapsed } from "./Time";

/** The status class: `run`, `done`, `fail` or `cancel`. */
function stateClass(view: ReturnType<typeof effectView>): string {
  if (view.live) return "run";
  if (["cancelled", "skipped", "declined"].includes(view.status)) return "cancel";
  if (view.status === "failed" || view.success === false) return "fail";
  return "done";
}

const STATE_TEXT: Record<string, string> = {
  run: "running",
  done: "done",
  fail: "failed",
  cancel: "cancelled",
};

/** Renders one effect step. */
export const StepItem = memo(function StepItem({ entry }: { entry: Obj }): ReactElement {
  const { transcript } = useApp();
  const id = entryId(entry);
  const key = `step:${id}`;
  const open = useTranscriptUi((s) => s.open[key] === true);
  const view = effectView(entry);
  view.verb = chromeStepLabel(entry, view.verb);
  view.target = chromeStepLabel(entry, view.target);
  const video = videoView(entry);
  if (video !== null) view.target = video.source;
  if (video !== null && !["declined", "skipped", "cancelled"].includes(view.status))
    view.verb = view.live ? "Reading video…" : "Video";
  const state = stateClass(view);
  const plugin = effectPluginAttribution(detailOf(entry));
  const label = `${open ? "Hide" : "Show"} details for ${view.verb} ${view.target}${plugin}`;
  const refusal = open ? headlessPluginRefusal(entry) : null;
  const outcome = refusal === null ? chromeOutcome(entry) : null;
  // A background command that could not start says why while the step is closed; the opened step shows the reason itself.
  const startFailure = open ? null : startFailureLine(view);
  return (
    <div className={`step ${state}`} data-kind={view.kind || "generic"} data-entry-id={id}>
      <button
        data-testid="transcript.step-item-toggle"
        type="button"
        className="step-h"
        aria-expanded={open}
        aria-label={label}
        title={label}
        onClick={() => {
          transcript.toggle(key);
        }}
      >
        <span className="verb">{view.verb}</span>
        <span className="target" title={view.target + plugin}>
          {view.target}
          {plugin === "" ? null : <span className="cmuted">{plugin}</span>}
        </span>
        <span className="smeta">
          {view.live ? (
            <Walker />
          ) : view.durationMs !== null && view.durationMs >= 1 ? (
            formatElapsed(view.durationMs)
          ) : null}
          <span className="sr">
            {view.status === "declined"
              ? "declined"
              : view.status === "skipped"
                ? "not run"
                : STATE_TEXT[state]}
          </span>
        </span>
      </button>
      {outcome === null ? null : (
        <p className="step-outcome" data-chrome-outcome="">
          {outcome}
        </p>
      )}
      {startFailure === null ? null : (
        <p className="step-outcome" data-start-failure="">
          {startFailure}
        </p>
      )}
      <VideoFrames entry={entry} />
      {open ? <StepBody entry={entry} view={view} refusal={refusal} /> : null}
    </div>
  );
});
