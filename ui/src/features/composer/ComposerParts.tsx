/**
 * Small composer pieces: the run bar (working, Stop, how Enter and Tab act), the list of
 * queued turns above the composer (edit or remove until they start), the chips for inserted context and
 * attached images, and the Retry row after an interrupted or failed turn.
 * Depends on: the composer store hooks, the composer model, Icon. Called by: Composer.
 * Invariants: render only; every button calls one composer action. Context chips show their label and
 * source only, never as editable text. A read document shows its facts and a Preview
 * button instead of its text.
 */
import { Badge, Button } from "../../components/Controls";
import { type ReactElement, useEffect, useRef } from "react";

import { Icon } from "../../components/Icon";
import { Walker } from "../../components/Walker";
import { TEXT, wording } from "../../vocabulary";
import { useAutoHeight } from "./autoHeight";
import type { ContextItem, ImageItem } from "./model/message";
import type { QueuedTurn } from "./model/session";
import type { CodeRef } from "../files/model/context";

/** The bar shown while a turn runs. */
export function RunBar({
  status,
  waiting = false,
  inputWaiting = false,
  unread = false,
  staleTurn = false,
  onStop,
  onShowPrompt,
}: {
  status: string;
  waiting?: boolean;
  inputWaiting?: boolean;
  unread?: boolean;
  staleTurn?: boolean;
  onStop: () => void;
  /** While a prompt waits, the status is a button that goes to it (the next one on each press). */
  onShowPrompt?: () => void;
}): ReactElement {
  return (
    <div className="runbar" role="status">
      {waiting ? <span className="px warn" aria-hidden="true" /> : <Walker />}
      <span className="runtext">
        {waiting && onShowPrompt !== undefined ? (
          <Button
            data-testid="composer.run-bar-show-prompt"
            appearance="link"
            onClick={onShowPrompt}
          >
            {status}
          </Button>
        ) : (
          status || "Working."
        )}
        {unread
          ? ""
          : staleTurn
            ? ` ${STALE_TURN_KEYS}.`
            : inputWaiting
              ? " Enter or Tab sends your message now."
              : waiting
                ? ""
                : " Enter steers, Tab queues the next prompt."}
      </span>
      <Button
        data-testid="composer.composer-parts-mini"
        type="button"
        appearance="compact"
        placement="stop"
        title="Stop the running turn"
        aria-label="Stop the running turn"
        onClick={onStop}
      >
        Stop
      </Button>
    </div>
  );
}

/** The queued turns, oldest first, each editable and removable until it starts. */
export function QueueList({
  items,
  editing,
  onEdit,
  onChange,
  onSave,
  onCancel,
  onRemove,
  paused = false,
  resuming = false,
  onResume,
  opening = null,
  held = null,
  saving = false,
  saveError = false,
  turnEnded = false,
}: {
  items: readonly QueuedTurn[];
  editing: { queueItemId: string; text: string } | null;
  onEdit: (item: QueuedTurn) => void;
  onChange: (text: string) => void;
  onSave: () => void;
  onCancel: () => void;
  onRemove: (id: string) => void;
  paused?: boolean;
  resuming?: boolean;
  onResume?: () => void;
  opening?: string | null;
  held?: string | null;
  saving?: boolean;
  saveError?: boolean;
  turnEnded?: boolean;
}): ReactElement | null {
  if (items.length === 0) return null;
  return (
    <ol className="queue" aria-label="Queued messages">
      {items.map((item, i) => (
        <li
          data-item-id={item.id}
          key={item.id}
          className="queue-item"
          data-queue-id={item.id}
          data-state={editing?.queueItemId === item.id ? "editing" : undefined}
        >
          <span className="queue-n">{String(i + 1)}</span>
          {paused ? <span className="queue-paused">Paused</span> : null}
          {paused && i === 0 && onResume !== undefined ? (
            <Button
              data-testid="composer.queue-resume"
              type="button"
              appearance="compact"
              disabled={resuming || editing !== null || opening !== null || held !== null}
              onClick={onResume}
            >
              Resume
            </Button>
          ) : null}
          {editing?.queueItemId === item.id ? (
            <>
              <span role="img" aria-label={TEXT.queueEditLock} title={TEXT.queueEditLock}>
                <Icon name="lock" size={12} />
              </span>
              <QueueField
                itemId={item.id}
                n={i + 1}
                text={editing.text}
                saving={saving}
                onChange={onChange}
                onSave={onSave}
                onCancel={onCancel}
              />
              <Button
                data-testid="composer.composer-parts-mini-2"
                data-item-id={item.id}
                type="button"
                appearance="compact"
                title="Save queued message (Enter)"
                aria-label="Save queued message (Enter)"
                onClick={onSave}
                disabled={saving}
              >
                {saving ? TEXT.queueEditSaving : "Save"}
              </Button>
              <Button
                data-testid="composer.composer-parts-mini-3"
                data-item-id={item.id}
                type="button"
                appearance="compact"
                title="Cancel queued message edit (Escape)"
                aria-label="Cancel queued message edit (Escape)"
                onClick={onCancel}
                disabled={saving}
              >
                Cancel
              </Button>
              {turnEnded ? (
                <span className="queue-edit-hint">{TEXT.queueEditTurnEnded}</span>
              ) : null}
              {saveError ? (
                <span className="key-problem queue-edit-hint" role="alert">
                  {TEXT.queueEditSaveError}
                </span>
              ) : null}
            </>
          ) : (
            <>
              <span className="queue-text" title={item.text}>
                {item.text || "(no text)"}
                {item.extras > 0 ? (
                  <span className="queue-extra"> +{String(item.extras)}</span>
                ) : null}
              </span>
              <Button
                data-testid="composer.composer-parts-on-edit"
                data-item-id={item.id}
                type="button"
                appearance="compact"
                title={
                  held === item.id
                    ? TEXT.queueEditHeld
                    : editing !== null || opening !== null || held !== null
                      ? TEXT.queueEditOther
                      : wording(TEXT.queueEditName, { n: String(i + 1) })
                }
                aria-label={wording(TEXT.queueEditName, { n: String(i + 1) })}
                disabled={editing !== null || opening !== null || held !== null}
                aria-busy={opening === item.id || undefined}
                onClick={() => {
                  onEdit(item);
                }}
              >
                {opening === item.id ? TEXT.queueEditOpening : "Edit"}
              </Button>
              <button
                data-testid="composer.composer-parts-on-remove"
                data-item-id={item.id}
                type="button"
                className="ibtn sm"
                aria-label="Remove the queued message"
                title="Remove the queued message"
                onClick={() => {
                  onRemove(item.id);
                }}
              >
                <Icon name="x" />
              </button>
            </>
          )}
        </li>
      ))}
    </ol>
  );
}

function QueueField({
  itemId,
  n,
  text,
  saving,
  onChange,
  onSave,
  onCancel,
}: {
  itemId: string;
  n: number;
  text: string;
  saving: boolean;
  onChange: (text: string) => void;
  onSave: () => void;
  onCancel: () => void;
}): ReactElement {
  const field = useRef<HTMLTextAreaElement>(null);
  useAutoHeight(field, text, 6);
  useEffect(() => {
    const el = field.current;
    if (el === null) return;
    el.focus();
    el.setSelectionRange(el.value.length, el.value.length);
  }, []);
  const name = wording(TEXT.queueEditName, { n: String(n) });
  return (
    <textarea
      ref={field}
      rows={1}
      data-testid="composer.queue-edit-field"
      data-item-id={itemId}
      className="queue-edit"
      aria-label={name}
      title={name}
      value={text}
      readOnly={saving}
      onChange={(event) => {
        onChange(event.target.value);
      }}
      onKeyDown={(event) => {
        if (saving) return;
        if (event.key === "Enter" && !event.shiftKey && !event.nativeEvent.isComposing) {
          event.preventDefault();
          onSave();
        }
        if (event.key === "Escape") {
          event.preventDefault();
          onCancel();
        }
      }}
    />
  );
}

/** The facts line of a read document's chip: "PDF · 3 pages · 4,210 characters". */
function docFacts(item: ContextItem): string {
  const doc = item.doc;
  if (doc === undefined) return "";
  const pages =
    doc.pages === null ? null : `${String(doc.pages)} page${doc.pages === 1 ? "" : "s"}`;
  return [
    doc.kindLabel,
    pages,
    doc.chars === 0 ? null : `${doc.chars.toLocaleString("en")} characters`,
  ]
    .filter((part) => part !== null)
    .join(" · ");
}

/** A read document as a chip: name, facts, "cut" when it was shortened, Preview. */
function DocContextChip({
  item,
  onRemove,
  onPreview,
}: {
  item: ContextItem;
  onRemove: () => void;
  onPreview: () => void;
}): ReactElement {
  return (
    <Badge
      data-item-id={item.id}
      presentation="document-context"
      data-context-id={item.id}
      data-doc-uri={item.uri}
    >
      <Icon name="file-text" size={14} />
      <b>{item.label}</b>
      <span className="mono">
        {docFacts(item)}
        {item.doc?.kept === null ? "" : " · shortened"}
      </span>
      <Button
        data-testid="composer.composer-parts-mini-4"
        type="button"
        appearance="compact"
        title={`Preview text from ${item.label}`}
        aria-label={`Preview text from ${item.label}`}
        onClick={onPreview}
      >
        Preview
      </Button>
      <button
        data-testid="composer.composer-parts-button"
        type="button"
        aria-label={`Remove ${item.label}`}
        title={`Remove ${item.label}`}
        onClick={onRemove}
      >
        <Icon name="x" />
      </button>
    </Badge>
  );
}

/** Inserted context, read documents and attached images, as removable chips. */
export function ChipsRow({
  context,
  images,
  onRemoveContext,
  onRemoveImage,
  onPreview,
  onOpenRef,
}: {
  context: readonly ContextItem[];
  images: readonly ImageItem[];
  onRemoveContext: (id: string) => void;
  onRemoveImage: (id: string) => void;
  /** Opens the preview of a read document's chip. */
  onPreview?: (id: string) => void;
  /** Opens a code chip's absolute file and range. */
  onOpenRef?: (ref: CodeRef) => void;
}): ReactElement | null {
  if (context.length === 0 && images.length === 0) return null;
  return (
    <div className="ctx-row" aria-label="Sent with the next message">
      {context.map((item) =>
        item.doc === undefined ? (
          <Badge
            data-item-id={item.id}
            key={item.id}
            presentation="context"
            data-context-id={item.id}
            title={item.text}
          >
            {item.ref === undefined ? (
              <b>{item.label}</b>
            ) : (
              <Button
                data-testid="composer.composer-parts-open-context"
                type="button"
                appearance="file-reference"
                title={`Open ${item.label} in the File tab`}
                aria-label={`Open ${item.label} in the File tab`}
                onClick={() => {
                  if (item.ref !== undefined) onOpenRef?.(item.ref);
                }}
              >
                <b>{item.label}</b>
              </Button>
            )}
            <span className="mono">{item.text}</span>
            <button
              data-testid="composer.composer-parts-on-remove-context"
              type="button"
              aria-label={`Remove ${item.label}`}
              title={`Remove ${item.label}`}
              onClick={() => {
                onRemoveContext(item.id);
              }}
            >
              <Icon name="x" />
            </button>
          </Badge>
        ) : (
          <DocContextChip
            key={item.id}
            item={item}
            onRemove={() => {
              onRemoveContext(item.id);
            }}
            onPreview={() => {
              onPreview?.(item.id);
            }}
          />
        ),
      )}
      {images.map((image) => (
        <span data-item-id={image.id} key={image.id} className="att" data-image-id={image.id}>
          <img src={`data:${image.mimeType};base64,${image.data}`} alt="" className="att-img" />
          <span className="att-name">{image.name}</span>
          <button
            data-testid="composer.composer-parts-on-remove-image"
            type="button"
            aria-label={`Remove ${image.name}`}
            title={`Remove ${image.name}`}
            onClick={() => {
              onRemoveImage(image.id);
            }}
          >
            <Icon name="x" />
          </button>
        </span>
      ))}
    </div>
  );
}

/** Offered after a turn that was declined, stopped or failed. */
export function RetryRow({
  problem,
  disabled = false,
  onRetry,
}: {
  problem: "declined" | "interrupted" | "failed";
  disabled?: boolean;
  onRetry: () => void;
}): ReactElement {
  return (
    <div className="retry-row">
      <span>
        {problem === "declined"
          ? "The last turn was declined."
          : problem === "interrupted"
            ? "The last turn was stopped."
            : "The last turn failed."}
      </span>
      <Button
        data-testid="composer.composer-parts-mini-5"
        type="button"
        appearance="compact"
        disabled={disabled}
        title="Retry the last turn"
        aria-label="Retry the last turn"
        onClick={onRetry}
      >
        <Icon name="rotate-ccw" /> Retry
      </Button>
    </div>
  );
}

const STALE_TURN_KEYS = "Enter or Tab starts a new turn";

/** Footer keys follow the shown turn's reachability. */
export function composerKeyHint(running: boolean, staleTurn: boolean): string {
  if (staleTurn) return STALE_TURN_KEYS;
  return running ? "Enter to steer · Tab to queue" : "Enter to send";
}
