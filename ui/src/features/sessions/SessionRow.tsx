/**
 * One session in the list: badge, title, unread dot, voice chat state, the mark for loops (recurring prompts),
 * local tags,
 * the folder chip (for a session outside its project's main folder), a "more" button and child fold controls.
 * Right click, the context-menu key, Shift+F10 and the more button open the same action menu; F2 renames,
 * Delete asks for the native delete confirmation (not on a subagent's row: Vibe deletes a subagent's chat only
 * with its parent). The row can be dragged onto a project or "Not in a
 * project" (with its children), and "Move to project…" in the menu is the keyboard way to do the same.
 * Depends on: AppContext, hooks, useGroups, dnd, Badge, RenameField, RowMenu, listModel (`RowNode`),
 * components/Icon. Called by: SessionRows. Invariants: the row never changes data
 * itself, it calls `sessions.*` / `groups.*` actions; the main button carries `data-session-id` and
 * `aria-current`; SessionRows owns child visibility and stable sibling identities.
 */
import { TEXT } from "../../vocabulary";
import { useHeldBy } from "./SessionHeldNote";
import { Badge } from "../../components/Controls";
import { useState } from "react";

import { createLazyComponent } from "../../components/LazyChunk";
import { Icon } from "../../components/Icon";
import { createStore, useStore } from "../../state/createStore";
import { BADGE_LABEL, isTemporaryFolder } from "../../state/sessionSummary";
import { NO_SESSION_TOOLS } from "../../state/sessionTools";
import { VOICE_CHAT_OFF, type VoiceChatState } from "../../state/voiceTypes";
import { useApp } from "../shell/AppContext";
import { useCoreState, useShellState } from "../shell/hooks";
import { ActivityMark } from "./ActivityMark";
import { LoopsTag } from "./LoopsTag";
import { PrTag } from "./PrTag";
import { PausedTag } from "./PausedTag";
import { UsingBrowserTag } from "./UsingBrowserTag";
import { dragSessions } from "./dnd";
import { beginSessionDrag } from "./listDrop";
import { childChatLabel, type RowNode } from "./listModel";
import { RenameField } from "./RenameField";
import { type MenuItem, RowMenu, menuGroups } from "../../components/RowMenu";
import { useGroupActions, useGroups } from "./useGroups";

/** Stands in for the retry store when the app has no core (no session actions). */
const NO_RETRIES = createStore<ReadonlySet<string>>(new Set());
const NO_VOICE_CHAT = createStore<VoiceChatState>(VOICE_CHAT_OFF);

/** Lazy session-row voice chat indicator; loaded only when voice chat activates. */
export const LazyVoiceChatTag = createLazyComponent({
  label: "voice chat status",
  testIdPrefix: "voice.chat-tag",
  load: async () => ({ default: (await import("../voice/VoiceChatTag")).VoiceChatTag }),
});

/** The row's session and its nested children: they move together. */
function ids(node: RowNode): string[] {
  return [node.session.id, ...node.children.flatMap(ids)];
}

/** One row; SessionRows renders descendants as stable siblings. */
export function SessionRow({
  node,
  depth = 0,
  hidden = false,
}: {
  node: RowNode;
  depth?: number;
  hidden?: boolean;
}) {
  const app = useApp();
  const { shell, sessions } = app;
  const s = node.session;
  const held = useHeldBy(s.id) !== null;
  const heldKind = useCoreState((state) => {
    if (state.held[s.id] !== undefined) return state.heldKind[s.id];
    const parent = Object.values(state.subagentCards).find(
      (card) => card.sessionId === s.id,
    )?.parentSessionId;
    return parent === undefined ? undefined : state.heldKind[parent];
  });
  const selected = useShellState((x) => x.selected === s.id);
  const expanded = useShellState((x) => x.expanded[s.id] === true);
  const [menu, setMenu] = useState<{ x: number; y: number } | null>(null);
  const [renaming, setRenaming] = useState(false);
  const hasChildren = node.children.length > 0;
  const childLabel = useCoreState(() =>
    childChatLabel(node.children, (id) => sessions?.deleteRefusal(id) != null),
  );
  const subagent = useCoreState(() => sessions?.deleteRefusal(s.id) != null);
  const retrying = useStore(sessions?.retrying ?? NO_RETRIES, (x) => x.has(s.id));
  const temporary = useStore(app.sessionTools?.store ?? NO_SESSION_TOOLS, (x) =>
    x.temporary.includes(s.id),
  );
  const groups = useGroupActions();
  const grouped = useGroups((g) => g.data !== null);
  const voiceChatActive = useStore(
    app.voice?.voiceChat.store ?? NO_VOICE_CHAT,
    (x) => x.on && x.owner === s.id,
  );
  const [dragging, setDragging] = useState(false);

  // A stuck session offers the two ways out first.
  const stuckItems: MenuItem[] = !s.stuck
    ? []
    : [
        retrying
          ? { id: "stop", label: "Stop trying", run: () => void sessions?.cancelReopen(s.id) }
          : { id: "retry", label: "Try again", run: () => void sessions?.retryReopen(s.id) },
        {
          id: "continue",
          label: "Continue in a new chat",
          run: () => void sessions?.continueInNew(s.id),
          separated: true,
        },
      ];
  // One menu grammar: open, then the session's own changes, copy and show, Archive, Delete last in red.
  // Items that cannot apply are left out (Pin on an archived session, Show folder without a folder).
  const items: MenuItem[] = menuGroups(
    stuckItems,
    [{ id: "open", label: "Open", run: () => void sessions?.open(s.id) }],
    [
      {
        id: "rename",
        label: "Rename",
        keys: "F2",
        run: () => {
          setRenaming(true);
        },
      },
      !s.archived && {
        id: "pin",
        label: s.pinned ? "Unpin" : "Pin to the top",
        run: () => void sessions?.pin(s.id, !s.pinned),
      },
      !s.archived &&
        !s.localOnly &&
        !s.neverRan &&
        !s.stuck &&
        !s.unread && {
          id: "mark-unread",
          label: TEXT.markChatUnread,
          disabled: held,
          run: () => void sessions?.markUnread(s.id),
        },
      groups !== null &&
        grouped && {
          id: "move",
          label: "Move to project…",
          run: () => {
            groups.openMover(ids(node), menu ?? { x: 24, y: 24 });
          },
        },
    ],
    [
      {
        // Export the whole session as Markdown, through the native save dialog.
        id: "export",
        label: "Export as Markdown…",
        run: () => void app.sessionTools?.exportSession(s.id),
      },
      s.cwd !== null && {
        id: "reveal",
        label: "Show folder",
        run: () => void sessions?.revealFolder(s.id),
      },
    ],
    [
      (s.archived || !s.neverRan) && {
        id: "archive",
        label: s.archived ? "Unarchive" : "Archive",
        run: () => void sessions?.archive(s.id, !s.archived),
      },
    ],
    [
      !subagent && {
        id: "delete",
        label: "Delete…",
        keys: "Delete",
        run: () => void sessions?.remove(s.id),
        danger: true,
      },
    ],
  );
  const openMenuAt = (x: number, y: number) => {
    setMenu({ x, y });
  };
  const status = BADGE_LABEL[s.badge];

  return (
    <div data-item-id={s.id} className="srow-wrap" hidden={hidden}>
      <div
        data-testid="sessions.session-row-div"
        className={`srow${s.unread ? " is-unread" : ""}${s.archived ? " is-archived" : ""}${dragging ? " is-dragging" : ""}`}
        data-depth={depth}
        style={depth > 0 ? { paddingLeft: depth * 14 } : undefined}
        draggable={groups !== null && grouped && !renaming}
        onDragStart={(e) => {
          e.stopPropagation();
          dragSessions(e.dataTransfer, ids(node));
          beginSessionDrag();
          setDragging(true);
        }}
        onDragEnd={() => {
          setDragging(false);
        }}
        onContextMenu={(e) => {
          e.preventDefault();
          openMenuAt(e.clientX, e.clientY);
        }}
      >
        {hasChildren ? (
          <button
            data-testid="sessions.session-row-toggle-expanded"
            type="button"
            className="twist"
            aria-expanded={expanded}
            aria-label={`${expanded ? "Hide" : "Show"} ${childLabel}`}
            title={`${expanded ? "Hide" : "Show"} ${childLabel}`}
            onClick={() => {
              shell.actions.toggleExpanded(s.id);
            }}
          >
            <Icon name="chevron-right" size={12} />
          </button>
        ) : (
          <span className="twist-gap" />
        )}
        {renaming ? (
          <div className="srow-main">
            <ActivityMark kind={s.badge} />
            <RenameField
              initial={s.title}
              onCommit={(title) => {
                setRenaming(false);
                void sessions?.rename(s.id, title);
              }}
              onCancel={() => {
                setRenaming(false);
              }}
            />
          </div>
        ) : (
          <button
            data-testid="sessions.session-row-open"
            type="button"
            className="srow-main"
            aria-current={selected}
            data-session-id={s.id}
            title={`${s.title} · ${status}${s.unread ? " · unread" : ""}${s.localOnly ? " · not saved by Vibe yet" : ""}`}
            onClick={() => void sessions?.open(s.id)}
            onKeyDown={(e) => {
              if (e.key === "F2") {
                e.preventDefault();
                setRenaming(true);
              } else if (e.key === "Delete" && !subagent) {
                e.preventDefault();
                void sessions?.remove(s.id);
              } else if (e.key === "ContextMenu" || (e.key === "F10" && e.shiftKey)) {
                e.preventDefault();
                const box = e.currentTarget.getBoundingClientRect();
                openMenuAt(box.left + 24, box.bottom);
              }
            }}
          >
            <ActivityMark kind={s.badge} />
            <span className="t">{s.title}</span>
            {s.pinned && (
              <Badge presentation="pin" role="img" aria-label="Pinned" title="Pinned">
                <Icon name="pin" size={12} />
              </Badge>
            )}
            {s.extraFolders.length > 0 && (
              <Badge presentation="session" title={`Also works in: ${s.extraFolders.join(", ")}`}>
                +{s.extraFolders.length}
                {s.extraFolders.length === 1 ? " folder" : " folders"}
              </Badge>
            )}
            {node.chip !== null && (
              <Badge presentation="folder" title={`Works in ${s.cwd ?? ""}`}>
                <Icon name="folder" size={12} />
                <span>{node.chip}</span>
              </Badge>
            )}
            {voiceChatActive && <LazyVoiceChatTag sessionId={s.id} />}
            <LoopsTag sessionId={s.id} />
            <PrTag sessionId={s.id} />
            <UsingBrowserTag sessionId={s.id} />
            <PausedTag sessionId={s.id} />
            {s.localOnly && (
              <Badge presentation="session" title="local">
                local
              </Badge>
            )}
            {/* In its own folder the chat sits in the "Temporary chats" group, which already says so. */}
            {temporary && !isTemporaryFolder(s.cwd) && (
              <Badge presentation="session" title="Temporary: deleted when you quit Vibe Work">
                temporary
              </Badge>
            )}
            {s.archived && (
              <Badge presentation="session" title="archived">
                archived
              </Badge>
            )}
          </button>
        )}
        {s.unread ? <span className="unread" role="img" aria-label="Unread" /> : <span />}
        <button
          data-testid="sessions.session-row-get-bounding-client-rect"
          type="button"
          className="srow-more"
          aria-label={`Actions for ${s.title}`}
          title={`Actions for ${s.title}`}
          aria-haspopup="menu"
          aria-expanded={menu !== null}
          onClick={(e) => {
            const box = e.currentTarget.getBoundingClientRect();
            openMenuAt(box.left, box.bottom + 2);
          }}
        >
          <Icon name="ellipsis" size={14} />
        </button>
      </div>
      {menu !== null && (
        <RowMenu
          at={menu}
          label={`Actions for ${s.title}`}
          heading={s.title}
          footer={
            held && !s.archived && !s.localOnly && !s.neverRan && !s.stuck && !s.unread
              ? heldKind === "terminal"
                ? TEXT.markChatUnreadHeldTerminal
                : TEXT.markChatUnreadHeldWindow
              : undefined
          }
          items={items}
          onClose={() => {
            setMenu(null);
          }}
        />
      )}
    </div>
  );
}
