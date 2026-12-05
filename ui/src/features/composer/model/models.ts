/**
 * The model and thinking pickers' data: the configured models from a runtime
 * snapshot (`RuntimeSnapshot.config.models`, `ModelConfigView`) or from `config/read` (`ConfigView`),
 * the session's current pick, and the thinking levels a model allows.
 * Depends on: protocol/core types, contextWindow (published full-window labels). Called by: the model menu,
 * the composer view, composerSession. Context labels never use stats or the runtime's compaction threshold.
 * Invariants: pure; unknown shapes give empty lists, never a throw. No cost hint: `ModelConfigView`
 * carries no prices (Vibe keeps prices in the `[[models]]` TOML entries, which the runtime view drops), so
 * the picker shows none rather than a guess.
 */
import type { JsonValue } from "../../../protocol/core";
import { offeredReasoning } from "../../../state/defaultReasoning";
import {
  alwaysThinks,
  effectiveLevel,
  listedRows,
  offeredLevels,
} from "../../../state/thinkingLevels";
import { modelTerm, TEXT, vocabulary } from "../../../vocabulary";
import { type Obj, obj } from "../../transcript/model/entries";
import { contextWindowLabel } from "./contextWindow";

/** Vibe's thinking levels (`ThinkingLevel`), lowest first. */
export const THINKING_LEVELS = Object.keys(vocabulary.thinkingLevels);

/** One configured model. */
export interface ModelChoice {
  alias: string;
  label: string;
  /** The saved default is shown while its catalog is unconfirmed; it cannot be picked yet. */
  waiting?: true;
  /** Levels this model accepts (all when Vibe does not say; High only for a model that always thinks). */
  thinkingLevels: readonly string[];
  /** The model always thinks (Large 4): any set level shows as High (`state/thinkingLevels`). */
  alwaysThinks?: true;
  supportsImages: boolean;
  /** One full-window label, from Mistral's model card or the custom model's configured count. */
  contextLabel: string;
  /** API model identity for the provider's thinking mapping, independent of a user alias. */
  apiModel?: string;
  /** Provider identity, so Mistral wire explanations do not describe a different backend. */
  provider?: string;
}

/** The `ConfigView` inside a runtime snapshot (`{config}`), a `config/read` reply, or itself. */
function configView(source: JsonValue | undefined): Obj | null {
  const o = obj(source);
  if (o === null) return null;
  const inner = obj(o["config"]);
  return inner ?? (Array.isArray(o["models"]) ? o : null);
}

/** Core's saved default when Vibe could not fetch the account model list. */
export function unresolvedDefaultAlias(source: JsonValue | undefined): string | null {
  const alias = obj(obj(source)?.["savedDefaultUnresolved"])?.["alias"];
  return typeof alias === "string" && alias !== "" ? alias : null;
}

/** Whether this runtime lacks rows from Mistral's account catalog. */
export function missingAccountModelRows(source: JsonValue | undefined): boolean {
  const config = configView(source);
  const rows = config?.["models"];
  return !(
    Array.isArray(rows) &&
    rows.some((row) => {
      const origin = obj(row)?.["source"];
      return origin === "catalog" || origin === "growthbook";
    })
  );
}

/** A local or project model can reuse a saved catalog alias for another backend. */
export function offeredModelAlias(source: JsonValue | undefined, alias: string): boolean {
  const rows = configView(source)?.["models"];
  return Array.isArray(rows) && rows.some((row) => obj(row)?.["alias"] === alias);
}

/** The existing unfetched-list view, not a diagnosis of network reachability. Used only for conditional copy. */
export function unfetchedAccountModels(source: JsonValue | undefined): boolean {
  return configView(source)?.["activeModelPinned"] === false && missingAccountModelRows(source);
}

/**
 * A loaded account catalog judges a saved pin, including the display of a detached chat. Only a model the catalog
 * names by its own id can be judged: a project or local alias answers to another wire name, and a folder read
 * that lists no project rows is no evidence that it is gone.
 */
export function unavailableSavedModel(source: JsonValue | undefined): boolean {
  const config = configView(source);
  const active = obj(config?.["activeModel"]);
  const alias = active?.["alias"];
  const wire = active?.["name"];
  return (
    config?.["activeModelPinned"] === true &&
    typeof alias === "string" &&
    alias !== "" &&
    (typeof wire !== "string" || wire === "" || wire === alias) &&
    !missingAccountModelRows(source) &&
    !offeredModelAlias(source, alias)
  );
}

function choiceOf(value: JsonValue): ModelChoice | null {
  const m = obj(value);
  const alias = m?.["alias"];
  if (m === null || typeof alias !== "string" || alias === "") return null;
  const display = m["displayName"];
  const levels = m["thinkingLevels"];
  const always = alwaysThinks(m);
  return {
    alias,
    label: modelTerm(alias, display).name,
    thinkingLevels: offeredLevels(
      always,
      Array.isArray(levels)
        ? levels.filter((l): l is string => typeof l === "string")
        : THINKING_LEVELS,
    ),
    ...(always ? { alwaysThinks: true as const } : {}),
    supportsImages: m["supportsImages"] === true,
    contextLabel: contextWindowLabel(m),
    ...(typeof m["provider"] === "string" ? { provider: m["provider"] } : {}),
    ...(typeof m["name"] === "string" ? { apiModel: m["name"] } : {}),
  };
}

/**
 * The configured models, in Vibe's order. Catalog and person-owned rows are both shown.
 */
export function modelChoices(source: JsonValue | undefined): ModelChoice[] {
  const config = configView(source);
  const models = config?.["models"];
  const rows = Array.isArray(models) ? models : [];
  const active = obj(config?.["activeModel"]);
  const inUse = active?.["alias"];
  const listed = listedRows(rows.map(obj), typeof inUse === "string" ? inUse : null);
  const choices = rows.flatMap((m) => {
    const row = obj(m);
    if (!listed(row)) return [];
    const choice = choiceOf(
      active !== null && row?.["alias"] === active["alias"] ? { ...row, ...active } : m,
    );
    return choice === null ? [] : [choice];
  });
  const waiting = unresolvedDefaultAlias(source);
  if (waiting !== null && !choices.some((choice) => choice.alias === waiting)) {
    choices.push({
      alias: waiting,
      label: `${modelTerm(waiting).name}${TEXT.modelWaitingSuffix}`,
      thinkingLevels: [],
      supportsImages: false,
      contextLabel: "",
      waiting: true,
    });
  }
  return choices;
}

/** The session's model alias and thinking level, as far as known. */
export interface CurrentPick {
  alias: string | null;
  effort: string | null;
  modelName?: string;
  modelDisplayName?: string;
}

/** Carry only the selected row's identity across startup; availability always comes from the core. */
export function selectedModel(
  source: JsonValue | undefined,
  alias: string | undefined | null,
): {
  modelName?: string;
  modelDisplayName?: string;
} {
  const model = modelChoices(source).find((model) => model.alias === alias);
  return model?.apiModel === undefined
    ? {}
    : { modelName: model.apiModel, modelDisplayName: model.label };
}

/**
 * The current pick: the runtime's active model (`config.activeModel.alias`, its `thinking`) when known,
 * else the session's own `model` / `reasoningEffort` fields. The active row can name a saved model outside the menu.
 */
export function currentPick(runtime: JsonValue | undefined, session: Obj | undefined): CurrentPick {
  const unconfirmed = obj(obj(runtime)?.["modelChoiceUnconfirmed"]);
  const savedAlias = unconfirmed?.["alias"];
  const savedLabel = unconfirmed?.["displayName"];
  if (
    unconfirmed?.["provider"] === "mistral" &&
    missingAccountModelRows(runtime) &&
    typeof savedAlias === "string" &&
    savedAlias !== "" &&
    !offeredModelAlias(runtime, savedAlias)
  ) {
    return {
      alias: savedAlias,
      effort: typeof unconfirmed["effort"] === "string" ? unconfirmed["effort"] : null,
      ...(typeof savedLabel === "string" && savedLabel !== ""
        ? { modelDisplayName: savedLabel }
        : {}),
    };
  }
  const active = obj(configView(runtime)?.["activeModel"] ?? null);
  const alias = active?.["alias"];
  const thinking = active?.["thinking"];
  const displayName = active?.["displayName"];
  const model = session?.["model"];
  const effort = session?.["reasoningEffort"];
  const hasActiveLabel =
    typeof alias === "string" &&
    alias !== "" &&
    typeof displayName === "string" &&
    displayName.trim() !== "" &&
    !offeredModelAlias(runtime, alias);
  return {
    alias: typeof alias === "string" ? alias : typeof model === "string" ? model : null,
    effort: typeof thinking === "string" ? thinking : typeof effort === "string" ? effort : null,
    ...(hasActiveLabel ? { modelDisplayName: displayName } : {}),
  };
}

/**
 * Resolves a new chat's held pick, then its configured pin, then the reported fallback.
 * A pinned active model takes precedence over the experiment fallback. Thinking follows the
 * selected model's reported default, with an offered saved preference or explicit held level taking precedence.
 */
export function newChatPick(
  config: JsonValue | undefined,
  held: CurrentPick = { alias: null, effort: null },
  defaultReasoning: string | null = null,
): CurrentPick {
  const unresolved = unresolvedDefaultAlias(config);
  if (unresolved !== null && held.alias === null)
    return { alias: unresolved, effort: held.effort ?? defaultReasoning };
  const view = configView(config);
  const active = currentPick(config, undefined);
  const fallback = view?.["defaultModelAlias"];
  const saved = obj(config)?.["savedDefaultAlias"];
  const configuredAlias =
    view?.["activeModelPinned"] === true && active.alias !== null
      ? active.alias
      : typeof saved === "string" && saved !== ""
        ? saved
        : typeof fallback === "string" && fallback !== ""
          ? fallback
          : active.alias;
  const alias = held.alias ?? configuredAlias;
  const models = view?.["models"];
  const model = Array.isArray(models) ? models.find((m) => obj(m)?.["alias"] === alias) : undefined;
  const thinking = obj(model)?.["thinking"];
  const effort =
    alias === active.alias && active.effort !== null
      ? active.effort
      : typeof thinking === "string"
        ? thinking
        : null;
  return {
    alias,
    effort: held.effort ?? configuredReasoning(config, alias, defaultReasoning) ?? effort,
  };
}

/**
 * A saved new-chat preference admitted by the resolved model's reported levels, else no override. For a model
 * that always thinks (Large 4) a saved level is High, its only level.
 */
export function configuredReasoning(
  config: JsonValue | undefined,
  alias: string | null,
  level: string | null,
): string | null {
  const models = configView(config)?.["models"];
  const model = obj(
    Array.isArray(models) ? models.find((m) => obj(m)?.["alias"] === alias) : undefined,
  );
  const always = alwaysThinks(model);
  const levels = model?.["thinkingLevels"];
  return offeredReasoning(
    effectiveLevel(always, level),
    Array.isArray(levels)
      ? offeredLevels(
          always,
          levels.filter((l): l is string => typeof l === "string"),
        )
      : levels,
  );
}

/** The saved model pin to apply before a first turn; unpinned defaults stay unpinned. */
export function configuredModelPin(config: JsonValue | undefined): string | null {
  return configView(config)?.["activeModelPinned"] === true
    ? currentPick(config, undefined).alias
    : null;
}

/** The label for an alias (the alias itself when the model is not configured). */
export function modelLabel(
  choices: readonly ModelChoice[],
  alias: string | null,
  savedLabel?: string,
): string {
  if (alias === null) return TEXT.model;
  return savedLabel ?? choices.find((c) => c.alias === alias)?.label ?? alias;
}
