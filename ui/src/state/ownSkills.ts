/**
 * Personal and project local-skill editors share one scoped controller per core.
 * Depends on the typed skillsLocal command, DocView and validation; Settings and the Debug API use it.
 * Drafts stay in memory across pane changes, and only the core chooses skill folders and applies changes to chats.
 */
import type { SkillsLocalRequest, SkillsLocalResult } from "../protocol/core";
import type { LocalSkillSummary, LocalSkillView } from "../protocol/generated/skills_1";
import { toCallError } from "../protocol/client/types";
import type { CoreController } from "./coreStore";
import { createStore } from "./createStore";
import { errorDetail } from "./errorDetail";
import { type DocView, isDirty } from "./instructions";
import {
  type OwnSkillValidation,
  ownSkillReadOnlyReason,
  validateOwnSkill,
} from "./ownSkillsValidation";

export { validateOwnSkill } from "./ownSkillsValidation";

type Field = "name" | "description" | "body";
type Origin = "user" | "debug-api";

/** The scope explicitly opened in the UI or Debug API for this core. */
const selectedRoots = new WeakMap<CoreController, string | null>();

/** The local-skill scope last selected for this core, if any. */
export function selectedOwnSkillsRoot(core: CoreController): string | null {
  return selectedRoots.get(core) ?? null;
}

/** The current local-skill draft and its source file state. */
export interface OwnSkillEditor {
  name: string;
  description: string;
  body: string;
  /** Null until the new skill has been saved. The folder name is immutable thereafter. */
  skill: LocalSkillView | null;
  view: DocView;
  validation: OwnSkillValidation;
  readOnlyReason: string | null;
}

/** The visible list, editor and pending operations for one local-skill scope. */
export interface OwnSkillsState {
  rows: LocalSkillSummary[];
  reservedNames: string[];
  editor: OwnSkillEditor | null;
  loading: boolean;
  error: string | null;
  trust: string | null;
  pending: string[];
  rowErrors: Record<string, string | undefined>;
}

const compose = (description: string, body: string) => `${description}\n\n${body}`;

function doc(skill: LocalSkillView | null, text: string, reason: string | null): DocView["doc"] {
  return {
    path: skill === null ? "" : `${skill.path}/SKILL.md`,
    folder: null,
    exists: skill !== null,
    text,
    editable: reason === null,
    note: reason,
    cliAvailable: null,
  };
}

function editorFor(skill: LocalSkillView | null, reservedNames: readonly string[]): OwnSkillEditor {
  const name = skill?.name ?? "";
  const description = skill?.description ?? "";
  const body = skill?.body ?? "";
  const text = compose(description, body);
  const readOnlyReason = skill === null ? null : ownSkillReadOnlyReason(skill);
  return {
    name,
    description,
    body,
    skill,
    readOnlyReason,
    validation: validateOwnSkill({
      name,
      description,
      body,
      reservedNames,
      existing: skill?.name ?? null,
    }),
    view: {
      doc: doc(skill, text, readOnlyReason),
      draft: text,
      draftBy: "user",
      busy: "idle",
      error: null,
      stale: false,
      notice: null,
      reviewing: false,
    },
  };
}

/** A new skill's name is unsaved even before its description or body changes. */
export function ownSkillDirty(editor: OwnSkillEditor | null): boolean {
  return editor !== null && (isDirty(editor.view) || (editor.skill === null && editor.name !== ""));
}

/** One Save predicate for the form and the Debug API route. */
export function ownSkillCanSave(editor: OwnSkillEditor, by: Origin): boolean {
  const { view, validation } = editor;
  return (
    view.doc !== null &&
    view.doc.editable &&
    view.busy === "idle" &&
    !view.stale &&
    isDirty(view) &&
    validation.name === null &&
    validation.description === null &&
    validation.body === null &&
    (view.reviewing || (by === "user" && view.draftBy === "user"))
  );
}

function saveError(thrown: unknown, existing: boolean): { text: string; stale: boolean } {
  const error = toCallError(thrown).error;
  if (existing && (error.code === "stale" || error.serverCode === "conflict"))
    return {
      text: "The skill changed after you opened it. Load the file again; your text stays in the editor.",
      stale: true,
    };
  if (error.serverCode === "busy") return { text: error.message, stale: false };
  const reason =
    error.code === "serverError" && error.serverCode !== "busy" && errorDetail.get() !== "details"
      ? "Vibe refused the write"
      : error.message;
  return {
    text: `Could not save the skill: ${reason}. Nothing was changed. Fix it and save again.`,
    stale: false,
  };
}

function savedNotice(
  result: Extract<SkillsLocalResult, { kind: "skill" }>,
  projectRoot: string | null,
  trust: string | null,
): string {
  if (result.loadNote !== undefined) return result.loadNote;
  if (result.loaded === false)
    return "Saved, but Vibe did not load it. Another skill may use the same name. Delete the other skill, or create this one again under a different name.";
  if (projectRoot !== null && trust === "untrusted")
    return "Saved. Vibe will not use project skills until the folder is trusted.";
  if (projectRoot !== null && trust === null)
    return "Saved. Vibe uses project skills only in trusted folders.";
  return (result.applied?.waiting ?? 0) > 0
    ? "Saved. Open chats use it after their current work finishes."
    : "Saved. Open chats use it from their next message.";
}

/** Creates the scoped controller; direct calls never accept an arbitrary folder from a control. */
function createOwnSkills(core: CoreController, projectRoot: string | null) {
  const select = () => selectedRoots.set(core, projectRoot);
  const store = createStore<OwnSkillsState>({
    rows: [],
    reservedNames: [],
    editor: null,
    loading: false,
    error: null,
    trust: null,
    pending: [],
    rowErrors: {},
  });
  const patch = (fields: Partial<OwnSkillsState>) => {
    store.set((state) => ({ ...state, ...fields }));
  };
  const patchEditor = (update: (editor: OwnSkillEditor) => OwnSkillEditor) => {
    store.set((state) => ({
      ...state,
      editor: state.editor === null ? null : update(state.editor),
    }));
  };
  const call = async (request: SkillsLocalRequest, by: Origin): Promise<SkillsLocalResult> => {
    const answer = await core.run(
      { type: "skillsLocal", request },
      by === "user" ? { origin: "window" } : undefined,
    );
    if (answer.type !== "skillsLocal") throw new Error("Unexpected own-skill answer.");
    return answer.result;
  };
  const canReplace = () => {
    const editor = store.get().editor;
    if (editor === null) return true;
    if (editor.view.busy !== "idle" || ownSkillDirty(editor)) {
      patchEditor((current) => ({
        ...current,
        view: {
          ...current.view,
          error: "Save or discard the open skill first.",
        },
      }));
      return false;
    }
    return true;
  };
  const refreshRows = async (by: Origin) => {
    patch({ loading: true, error: null });
    try {
      const result = await call({ op: "list", projectRoot }, by);
      if (result.kind !== "list") throw new Error("Unexpected own-skill list.");
      const reservedNames = [
        ...new Set([...result.reservedNames, ...result.skills.map((skill) => skill.name)]),
      ];
      const editor = store.get().editor;
      patch({
        rows: result.skills,
        reservedNames,
        editor:
          editor === null
            ? null
            : {
                ...editor,
                validation: validateOwnSkill({
                  name: editor.name,
                  description: editor.description,
                  body: editor.body,
                  reservedNames,
                  existing: editor.skill?.name ?? null,
                }),
              },
        loading: false,
      });
    } catch (thrown) {
      patch({ loading: false, error: toCallError(thrown).error.message });
    }
  };
  const actionsFor = (by: Origin) => {
    const actions = {
      async load() {
        select();
        await refreshRows(by);
      },
      newSkill() {
        select();
        if (!canReplace()) return;
        patch({ editor: editorFor(null, store.get().reservedNames), error: null });
      },
      async open(name: string) {
        select();
        if (!canReplace()) return;
        patch({ loading: true, error: null });
        try {
          const result = await call({ op: "read", name, projectRoot }, by);
          if (result.kind !== "skill") throw new Error("Unexpected own-skill read.");
          patch({ editor: editorFor(result.skill, store.get().reservedNames), loading: false });
        } catch (thrown) {
          patch({ loading: false, error: toCallError(thrown).error.message });
        }
      },
      type(field: Field, text: string) {
        select();
        patchEditor((editor) => {
          if (editor.readOnlyReason !== null || editor.view.busy !== "idle") return editor;
          if (field === "name" && editor.skill !== null) return editor;
          const next = { ...editor, [field]: text };
          const draft = compose(next.description, next.body);
          const validation = validateOwnSkill({
            name: next.name,
            description: next.description,
            body: next.body,
            reservedNames: store.get().reservedNames,
            existing: next.skill?.name ?? null,
          });
          const isBaseline =
            draft === editor.view.doc?.text && (next.skill !== null || next.name === "");
          return {
            ...next,
            validation,
            view: {
              ...editor.view,
              draft,
              draftBy: by === "debug-api" ? "debug-api" : isBaseline ? "user" : editor.view.draftBy,
              reviewing: false,
              error: null,
              notice: null,
            },
          };
        });
      },
      review() {
        select();
        patchEditor((editor) =>
          ownSkillDirty(editor) &&
          editor.view.doc?.editable === true &&
          editor.view.busy === "idle" &&
          !editor.view.stale
            ? { ...editor, view: { ...editor.view, reviewing: true, error: null } }
            : editor,
        );
      },
      back() {
        select();
        patchEditor((editor) => ({
          ...editor,
          view: { ...editor.view, reviewing: false },
        }));
      },
      discard() {
        select();
        patchEditor((editor) => {
          const name = editor.skill?.name ?? "";
          const description = editor.skill?.description ?? "";
          const body = editor.skill?.body ?? "";
          return {
            ...editor,
            name,
            description,
            body,
            validation: validateOwnSkill({
              name,
              description,
              body,
              reservedNames: store.get().reservedNames,
              existing: editor.skill?.name ?? null,
            }),
            view: {
              ...editor.view,
              draft: compose(description, body),
              draftBy: "user",
              reviewing: false,
              error: null,
              notice: null,
              stale: false,
            },
          };
        });
      },
      async reload() {
        select();
        const prior = store.get().editor;
        if (prior?.skill === null || prior === null) return;
        try {
          const result = await call({ op: "read", name: prior.skill.name, projectRoot }, by);
          if (result.kind !== "skill") throw new Error("Unexpected own-skill read.");
          const fresh = editorFor(result.skill, store.get().reservedNames);
          const keep = ownSkillDirty(prior);
          patch({
            editor: keep
              ? {
                  ...fresh,
                  description: prior.description,
                  body: prior.body,
                  validation: validateOwnSkill({
                    name: fresh.name,
                    description: prior.description,
                    body: prior.body,
                    reservedNames: store.get().reservedNames,
                    existing: fresh.name,
                  }),
                  view: {
                    ...fresh.view,
                    draft: compose(prior.description, prior.body),
                    draftBy: prior.view.draftBy,
                    reviewing: false,
                  },
                }
              : fresh,
          });
        } catch (thrown) {
          patchEditor((editor) => ({
            ...editor,
            view: { ...editor.view, error: toCallError(thrown).error.message },
          }));
        }
      },
      async save() {
        select();
        const editor = store.get().editor;
        if (editor === null || !ownSkillCanSave(editor, by)) return;
        const request: SkillsLocalRequest = {
          op: "write",
          name: editor.name,
          description: editor.description,
          body: editor.body,
          assets: editor.skill?.assets ?? {},
          projectRoot,
          ...(editor.skill === null ? {} : { expectedVersion: editor.skill.version }),
        };
        patchEditor((current) => ({
          ...current,
          view: { ...current.view, busy: "saving", error: null, notice: null },
        }));
        try {
          const result = await call(
            request,
            by === "debug-api" || editor.view.draftBy === "debug-api" ? "debug-api" : by,
          );
          if (result.kind !== "skill") throw new Error("Unexpected own-skill save.");
          const saved = editorFor(result.skill, store.get().reservedNames);
          patch({
            editor: {
              ...saved,
              view: {
                ...saved.view,
                notice: savedNotice(result, projectRoot, store.get().trust),
              },
            },
          });
          await refreshRows(by);
        } catch (thrown) {
          const failure = saveError(thrown, editor.skill !== null);
          patchEditor((current) => ({
            ...current,
            view: {
              ...current.view,
              busy: "idle",
              error: failure.text,
              stale: failure.stale,
            },
          }));
        }
      },
      async enable(name: string, enabled: boolean) {
        select();
        const row = store.get().rows.find((item) => item.name === name);
        if (row === undefined || row.locked || store.get().pending.includes(name)) return;
        patch({
          pending: [...store.get().pending, name],
          rowErrors: { ...store.get().rowErrors, [name]: undefined },
        });
        try {
          const result = await call({ op: "setEnabled", name, enabled, projectRoot }, by);
          if (result.kind !== "skill") throw new Error("Unexpected own-skill switch.");
          patch({
            rows: store.get().rows.map((item) => (item.name === name ? result.skill : item)),
          });
        } catch (thrown) {
          patch({
            rowErrors: { ...store.get().rowErrors, [name]: toCallError(thrown).error.message },
          });
        } finally {
          patch({ pending: store.get().pending.filter((item) => item !== name) });
        }
      },
      async delete(name: string) {
        select();
        if (store.get().editor?.skill?.name === name && !canReplace())
          return "Save or discard the open skill first.";
        if (
          !store.get().rows.some((item) => item.name === name) ||
          store.get().pending.includes(name)
        )
          return;
        const editor = store.get().editor;
        patch({
          pending: [...store.get().pending, name],
          rowErrors: { ...store.get().rowErrors, [name]: undefined },
          editor:
            editor?.skill?.name === name
              ? { ...editor, view: { ...editor.view, busy: "loading", error: null } }
              : editor,
        });
        try {
          const result = await call({ op: "delete", name, projectRoot }, by);
          if (result.kind !== "deleted") throw new Error("Unexpected own-skill delete.");
          patch({
            rows: store.get().rows.filter((item) => item.name !== name),
            editor: store.get().editor?.skill?.name === name ? null : store.get().editor,
          });
          await refreshRows(by);
        } catch (thrown) {
          const failure = toCallError(thrown).error;
          if (failure.code !== "confirmationDeclined")
            patch({
              rowErrors: {
                ...store.get().rowErrors,
                [name]: "Could not delete the skill. Check its folder and try again.",
              },
            });
        } finally {
          const current = store.get().editor;
          patch({
            pending: store.get().pending.filter((item) => item !== name),
            editor:
              current?.skill?.name === name && current.view.busy === "loading"
                ? { ...current, view: { ...current.view, busy: "idle" } }
                : current,
          });
        }
      },
    };
    return actions;
  };
  const actions = actionsFor("user");
  return {
    store,
    actions,
    debugApi: actionsFor("debug-api"),
    setTrust(trust: string | null) {
      select();
      patch({ trust });
    },
  };
}

/** Actions and state for one core and local-skill scope. */
export type OwnSkills = ReturnType<typeof createOwnSkills>;

/** The Settings and Debug API route use the same controller for one core and scope. */
const controllers = new WeakMap<CoreController, Map<string | null, OwnSkills>>();

/** Reuse the controller for one core and project root across settings panes. */
export function ownSkillsFor(core: CoreController, projectRoot: string | null): OwnSkills {
  let scopes = controllers.get(core);
  if (scopes === undefined) {
    scopes = new Map();
    controllers.set(core, scopes);
  }
  let found = scopes.get(projectRoot);
  if (found === undefined) {
    found = createOwnSkills(core, projectRoot);
    scopes.set(projectRoot, found);
  }
  return found;
}
