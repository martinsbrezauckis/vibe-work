/**
 * Own-skill actions of ui/skills, sharing the Settings controllers and their reviewed drafts.
 * Depends on ownSkills and AppContext; called by skillsRoutes. Each app selects its own scope.
 * A supplied delete scope is checked against that selection; omitted scope follows the shown UI.
 */
import {
  ownSkillCanSave,
  ownSkillDirty,
  ownSkillsFor,
  selectedOwnSkillsRoot,
} from "../../state/ownSkills";
import { UiControlError } from "../../state/uiControl";
import type { App } from "../shell/AppContext";

function rootOf(app: App): string | null {
  return app.core === null ? null : selectedOwnSkillsRoot(app.core);
}

function controller(app: App) {
  if (app.core === null) throw new UiControlError("serverUnavailable", "the app has no core");
  return ownSkillsFor(app.core, rootOf(app));
}

function fields(input: Record<string, unknown>, allowed: readonly string[]): void {
  const extra = Object.keys(input).find((key) => key !== "action" && !allowed.includes(key));
  if (extra !== undefined) throw new UiControlError("invalidParams", `unknown field ${extra}`);
}

function text(input: Record<string, unknown>, key: string): string {
  const value = input[key];
  if (typeof value === "string" && value !== "") return value;
  throw new UiControlError("invalidParams", `${key} must be a non-empty string`);
}

function row(app: App, name: string) {
  const found = controller(app)
    .store.get()
    .rows.find((entry) => entry.name === name);
  if (found === undefined)
    throw new UiControlError("notFound", `no own skill named ${name} is listed`);
  return found;
}

/** Current own scope, rows and the same editor state that the Settings section renders. */
export function ownSkillsState(app: App): unknown {
  if (app.core === null) return null;
  const value = controller(app).store.get();
  return {
    projectRoot: rootOf(app),
    ...value,
    dirty: value.editor !== null && ownSkillDirty(value.editor),
  };
}

/** Performs one own action. Unknown or malformed actions never become an ordinary Tools action. */
export async function handleOwnSkills(app: App, input: Record<string, unknown>): Promise<void> {
  const action = input["action"];
  if (action === "ownList") {
    fields(input, ["scope", "projectRoot"]);
    const scope = input["scope"];
    let root: string | null;
    if (scope === "personal") {
      if (input["projectRoot"] !== undefined && input["projectRoot"] !== null)
        throw new UiControlError("invalidParams", "personal skills have no projectRoot");
      root = null;
    } else if (scope === "project") {
      root = text(input, "projectRoot");
    } else {
      throw new UiControlError("invalidParams", "scope must be personal or project");
    }
    if (app.core === null) throw new UiControlError("serverUnavailable", "the app has no core");
    await ownSkillsFor(app.core, root).debugApi.load();
    return;
  }
  const own = controller(app);
  const a = own.debugApi;
  switch (action) {
    case "ownNew":
      fields(input, []);
      if (own.store.get().editor !== null && ownSkillDirty(own.store.get().editor))
        throw new UiControlError("invalidParams", "Save or discard the open skill first.");
      a.newSkill();
      return;
    case "ownOpen": {
      fields(input, ["name"]);
      const name = row(app, text(input, "name")).name;
      const editor = own.store.get().editor;
      if (editor !== null && ownSkillDirty(editor))
        throw new UiControlError("invalidParams", "Save or discard the open skill first.");
      await a.open(name);
      return;
    }
    case "ownType": {
      fields(input, ["field", "text"]);
      const field = input["field"];
      const value = input["text"];
      if (field !== "name" && field !== "description" && field !== "body")
        throw new UiControlError("invalidParams", "field must be name, description or body");
      if (typeof value !== "string")
        throw new UiControlError("invalidParams", "text must be a string");
      const editor = own.store.get().editor;
      if (editor === null || editor.view.doc?.editable !== true || editor.view.busy !== "idle")
        throw new UiControlError("invalidParams", "Open an editable skill first.");
      if (field === "name" && editor.view.doc.exists)
        throw new UiControlError("invalidParams", "An existing skill's name cannot be changed.");
      a.type(field, value);
      return;
    }
    case "ownReview": {
      fields(input, []);
      const editor = own.store.get().editor;
      if (
        editor === null ||
        editor.view.doc?.editable !== true ||
        editor.view.busy !== "idle" ||
        editor.view.stale ||
        !ownSkillDirty(editor) ||
        Object.values(editor.validation).some((problem) => problem !== null)
      )
        throw new UiControlError(
          "invalidParams",
          "Open a valid changed skill before reviewing it.",
        );
      a.review();
      return;
    }
    case "ownSave": {
      fields(input, []);
      const editor = own.store.get().editor;
      if (editor === null || !ownSkillCanSave(editor, "debug-api"))
        throw new UiControlError(
          "invalidParams",
          "Review any external draft and fix the fields before saving the skill.",
        );
      await a.save();
      return;
    }
    case "ownDiscard":
      fields(input, []);
      a.discard();
      return;
    case "ownEnable": {
      fields(input, ["name", "enabled"]);
      if (typeof input["enabled"] !== "boolean")
        throw new UiControlError("invalidParams", "enabled must be true or false");
      const selected = row(app, text(input, "name"));
      if (selected.locked) throw new UiControlError("invalidParams", "Set in Vibe's settings file");
      await a.enable(selected.name, input["enabled"]);
      return;
    }
    case "ownDelete": {
      fields(input, ["name", "projectRoot"]);
      if (Object.hasOwn(input, "projectRoot")) {
        const root = input["projectRoot"];
        if ((root !== null && (typeof root !== "string" || root === "")) || root !== rootOf(app))
          throw new UiControlError(
            "invalidParams",
            "projectRoot must match the selected own skill scope",
          );
      }
      const refusal = await a.delete(row(app, text(input, "name")).name);
      if (refusal !== undefined) throw new UiControlError("invalidParams", refusal);
      return;
    }
    default:
      throw new UiControlError("invalidParams", `unknown own skill action ${String(action)}`);
  }
}
