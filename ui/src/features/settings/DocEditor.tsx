/**
 * One instruction editor: an `AGENTS.md` file shown as the file (its name and path), its text and Save. Shared by
 * personal and project settings.
 * Depends on: useInstructions, DiffPreview, state/instructions. Called by: InstructionsSettings, ProjectSettings.
 * Invariants: the person's Save writes the editor's text at once; text a Debug API client wrote is labelled and saved
 * only from the review step, which shows the diff of exactly what Save writes; a file the app may not edit (a link,
 * a folder, not text) shows the reason and no editor; every failure is shown as text.
 */
import { TEXT } from "../../vocabulary";
import { Button, LinkButton } from "../../components/Controls";
import { PathLine } from "../../components/PathLine";
import {
  ACT_BACK_TO_EDITING,
  ACT_DISCARD_CHANGES,
  ACT_LOAD_FILE_AGAIN,
  ACT_REVIEW_CHANGES,
  ACT_SAVE,
} from "./actionLabels";
import { type ReactNode, useState } from "react";

import { type DocView, isDirty, reviewDiff } from "../../state/instructions";
import { DiffPreview } from "./DiffPreview";
import { useInstructionsController, useInstructionsState } from "./useInstructions";

interface Props {
  scope: "personal";
  title: string;
  /** Plain words under the title, if any. */
  blurb?: ReactNode;
  /** Extra controls next to the editor's buttons (the CLI copy button). */
  extra?: ReactNode;
}

/** The editor. */
export function DocEditor({ scope, title, blurb, extra }: Props) {
  const controller = useInstructionsController();
  const view = useInstructionsState((s) => s[scope]);
  if (controller === null) return null;
  return (
    <DocEditorView
      scope={scope}
      title={title}
      blurb={blurb}
      extra={extra}
      view={view}
      actions={{
        setDraft: (text) => {
          controller.setDraft(scope, text);
        },
        review: () => {
          controller.review(scope);
        },
        discard: () => {
          controller.discard(scope);
        },
        save: () => controller.save(scope),
        back: () => {
          controller.back(scope);
        },
        reload: () => controller.load(scope, true),
      }}
    />
  );
}

/** Pure shared editor: the caller owns document loading and reviewed saves. */
export function DocEditorView(props: Parameters<typeof DocEditorBody>[0]) {
  return (
    <DocEditorBody key={JSON.stringify([props.scope, props.view.doc?.path ?? null])} {...props} />
  );
}

function DocEditorBody({
  scope,
  title,
  blurb,
  extra,
  fields,
  editorText,
  editorLabel,
  editorErrorId,
  dirty: dirtyOverride,
  reloadDiscardsDraft = true,
  valid = true,
  view,
  actions,
}: {
  scope: string;
  title: string;
  blurb?: ReactNode;
  extra?: ReactNode;
  /** Optional fields shared by editors with structured metadata above the text body. */
  fields?: ReactNode;
  /** The visible text when the caller stores a composed draft for review. */
  editorText?: string;
  editorLabel?: string;
  editorErrorId?: string | undefined;
  /** A structured field can be dirty while the composed document text is unchanged. */
  dirty?: boolean;
  /** Whether reloading replaces unsaved text. */
  reloadDiscardsDraft?: boolean;
  valid?: boolean;
  view: DocView;
  actions: {
    setDraft: (text: string) => void;
    review: () => void;
    discard: () => void;
    save: () => Promise<void>;
    back: () => void;
    reload: () => Promise<void>;
  };
}) {
  const doc = view.doc;
  const dirty = dirtyOverride ?? isDirty(view);
  const editable = doc !== null && doc.editable;
  const busy = view.busy !== "idle";
  const id = `instructions-${scope}`;
  const [pending, setPending] = useState<{
    action: "discard" | "reload";
    path: string;
    draft: string;
  } | null>(null);
  const confirmed = (action: "discard" | "reload") =>
    dirty &&
    pending?.action === action &&
    pending.path === doc?.path &&
    pending.draft === view.draft;
  const destructive = (action: "discard" | "reload") => {
    if (!dirty || (action === "reload" && !reloadDiscardsDraft) || confirmed(action)) {
      setPending(null);
      if (action === "discard") actions.discard();
      else void actions.reload();
      return;
    }
    setPending({ action, path: doc?.path ?? "", draft: view.draft });
  };

  return (
    <div className="instr" data-scope={scope}>
      <h4 id={`${id}-title`}>{title}</h4>
      {blurb !== undefined && <p className="key-line">{blurb}</p>}
      {doc !== null && doc.path !== "" && (
        <div className="key-field-hint ui-help" data-testid={`${id}-path`}>
          <PathLine path={doc.path} />
          {/* The personal file can hold only Vibe Work's managed note, which the editor does not show. */}
          {doc.exists || scope === "personal" ? null : <span>Not created yet.</span>}
        </div>
      )}
      {doc?.note != null && <p className="key-field-hint ui-help">{doc.note}</p>}
      {fields}
      {editable && !view.reviewing && (
        <textarea
          data-testid="settings.doc-editor-set-draft"
          id={id}
          className="instr-text"
          aria-label={editorLabel}
          aria-labelledby={editorLabel === undefined ? `${id}-title` : undefined}
          aria-invalid={editorErrorId === undefined ? undefined : true}
          aria-describedby={editorErrorId}
          rows={7}
          spellCheck={false}
          value={editorText ?? view.draft}
          disabled={busy}
          onChange={(e) => {
            actions.setDraft(e.target.value);
          }}
        />
      )}
      {view.draftBy === "debug-api" && (
        <p className="key-field-hint ui-help" role="note" data-draft-by="debug-api">
          An external client (the Debug API) wrote text in this editor, not you. Read it before you
          save.
        </p>
      )}
      {view.reviewing && <DiffPreview lines={reviewDiff(view)} />}
      <div className="set-actions">
        {editable && !view.reviewing && (
          <>
            {view.draftBy === "debug-api" ? (
              <Button
                data-testid="settings.doc-editor-review"
                type="button"
                shape="outlined"
                disabled={!dirty || busy || view.stale || !valid}
                onClick={() => {
                  actions.review();
                }}
              >
                {ACT_REVIEW_CHANGES}
              </Button>
            ) : (
              <Button
                data-testid="settings.doc-editor-save-now"
                type="button"
                shape="outlined"
                variant="primary"
                disabled={!dirty || busy || view.stale || !valid}
                onClick={() => {
                  void actions.save();
                }}
              >
                {view.busy === "saving" ? TEXT.queueEditSaving : ACT_SAVE}
              </Button>
            )}
            {dirty && (
              <Button
                variant="danger"
                data-testid="settings.doc-editor-discard"
                type="button"
                shape="outlined"
                disabled={busy}
                onClick={() => {
                  destructive("discard");
                }}
              >
                {confirmed("discard") ? "Discard my changes" : ACT_DISCARD_CHANGES}
              </Button>
            )}
            {extra}
          </>
        )}
        {view.reviewing && (
          <>
            <Button
              data-testid="settings.doc-editor-save"
              type="button"
              shape="outlined"
              variant="primary"
              disabled={busy || view.stale || !valid}
              onClick={() => {
                void actions.save();
              }}
            >
              {view.busy === "saving" ? TEXT.queueEditSaving : ACT_SAVE}
            </Button>
            <Button
              data-testid="settings.doc-editor-back"
              type="button"
              shape="outlined"
              disabled={busy}
              onClick={() => {
                actions.back();
              }}
            >
              {ACT_BACK_TO_EDITING}
            </Button>
          </>
        )}
        {view.stale && (
          <Button
            data-testid="settings.doc-editor-reload"
            type="button"
            shape="outlined"
            onClick={() => {
              destructive("reload");
            }}
          >
            {confirmed("reload") ? "Load file again and discard my changes" : ACT_LOAD_FILE_AGAIN}
          </Button>
        )}
      </div>
      {pending !== null && confirmed(pending.action) && (
        <p className="key-field-hint ui-help" role="status">
          Are you sure? This will discard your unsaved changes.{" "}
          <LinkButton
            data-testid="settings.doc-editor-keep-editing"
            onClick={() => {
              setPending(null);
            }}
          >
            Keep editing
          </LinkButton>
        </p>
      )}
      {view.notice !== null && (
        <p className="key-field-hint ui-help" role="status">
          {view.notice}
        </p>
      )}
      {view.error !== null && (
        <p className="key-problem" role="alert">
          {view.error}
        </p>
      )}
    </div>
  );
}
