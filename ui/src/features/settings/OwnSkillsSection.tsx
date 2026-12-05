/**
 * Personal and project local skills editor. The shared document editor owns Save and reviewed diffs;
 * ownSkills state owns Vibe calls and keeps the exact read assets/version through a write.
 * Called by Settings > Instructions and the project settings pane.
 */
import { useEffect, useMemo, useRef } from "react";
import { Button, LinkButton, Switch } from "../../components/Controls";
import { EmptyState } from "../../components/EmptyState";
import { useStore } from "../../state/createStore";
import { ownSkillDirty, ownSkillsFor } from "../../state/ownSkills";
import type { CoreController } from "../../state/coreStore";
import { useApp } from "../shell/AppContext";
import { NO_PROJECT_SETTINGS_TO_TRUST } from "../../state/sessionActions";
import { useCoreState } from "../shell/hooks";
import { DocEditorView } from "./DocEditor";
import { plural } from "./allowed/wording";

type Scope = "personal" | "project";
interface Props {
  scope: Scope;
  projectRoot: string | null;
  trust?: string | null;
  trustable?: boolean | undefined;
  onChanged?: (() => void) | undefined;
  onTrust?: (() => void) | undefined;
}

const IDS = {
  personal: {
    new: "settings.own-skill-new",
    toggle: "settings.own-skill-toggle",
    edit: "settings.own-skill-edit",
    delete: "settings.own-skill-delete",
    nameField: "settings.own-skill-name",
    description: "settings.own-skill-description",
  },
  project: {
    new: "projects.own-skill-new",
    toggle: "projects.own-skill-toggle",
    edit: "projects.own-skill-edit",
    delete: "projects.own-skill-delete",
    nameField: "projects.own-skill-name",
    description: "projects.own-skill-description",
  },
} as const;

/** Outer boundary preserves React hook order when a window has no core. */
export function OwnSkillsSection(props: Props) {
  const { core } = useApp();
  const running = useCoreState((state) => state.server.phase === "running");
  if (core === null || !running) return null;
  return (
    <OwnSkillsLive
      key={`${props.scope}:${props.projectRoot ?? "personal"}`}
      core={core}
      {...props}
    />
  );
}

function OwnSkillsLive({
  core,
  scope,
  projectRoot,
  trust,
  trustable,
  onChanged,
  onTrust,
}: Props & { core: CoreController }) {
  const controller = useMemo(() => ownSkillsFor(core, projectRoot), [core, projectRoot]);
  const state = useStore(controller.store, (s) => s);
  const nameRef = useRef<HTMLInputElement>(null);
  const descriptionRef = useRef<HTMLInputElement>(null);
  const sectionRef = useRef<HTMLElement>(null);
  const focusTarget = useRef<"name" | "description" | null>(null);
  const ids = IDS[scope];
  const editor = state.editor;
  const titleId = `own-skills-${scope}-title`;
  const dirty = editor !== null && ownSkillDirty(editor);
  const busy =
    state.loading || state.pending.length > 0 || (editor !== null && editor.view.busy !== "idle");

  useEffect(() => {
    void controller.actions.load();
  }, [controller]);
  useEffect(() => {
    if (scope === "project") controller.setTrust(trust ?? null);
  }, [controller, scope, trust]);
  useEffect(() => {
    if (editor === null || focusTarget.current === null) return;
    if (focusTarget.current === "name") nameRef.current?.focus();
    else descriptionRef.current?.focus();
    focusTarget.current = null;
  }, [editor]);

  const focusRow = (name: string | null): void => {
    if (name === null) {
      sectionRef.current?.querySelector<HTMLButtonElement>(`[data-testid="${ids.new}"]`)?.focus();
      return;
    }
    const row = Array.from(
      sectionRef.current?.querySelectorAll<HTMLElement>("[data-item-id]") ?? [],
    ).find((element) => {
      return element.dataset["itemId"] === name;
    });
    row?.querySelector<HTMLButtonElement>(`[data-testid="${ids.edit}"]`)?.focus();
  };
  const open = (name: string): void => {
    focusTarget.current = "description";
    void controller.actions.open(name);
  };
  const save = async (): Promise<void> => {
    const name = editor?.name ?? null;
    await controller.actions.save();
    if (controller.store.get().editor?.view.error === null) {
      onChanged?.();
      window.setTimeout(() => {
        focusRow(name);
      }, 0);
    }
  };
  const discard = (): void => {
    controller.actions.discard();
    focusRow(editor?.skill === null ? null : (editor?.name ?? null));
  };
  const remove = (name: string): void => {
    void controller.actions.delete(name).then(() => {
      if (!controller.store.get().rows.some((row) => row.name === name)) {
        onChanged?.();
        window.setTimeout(() => {
          if (ownSkillDirty(controller.store.get().editor)) descriptionRef.current?.focus();
          else focusRow(null);
        }, 0);
      }
    });
  };

  return (
    <section
      ref={sectionRef}
      className="own-skills"
      aria-labelledby={titleId}
      data-setting={scope === "personal" ? "own-skills" : undefined}
    >
      <div className="key-actions wrap own-skills-heading">
        {scope === "personal" ? <h3 id={titleId}>Your skills</h3> : <h4 id={titleId}>Skills</h4>}
        <Button
          data-testid={scope === "personal" ? "settings.own-skill-new" : "projects.own-skill-new"}
          type="button"
          shape="outlined"
          disabled={busy || dirty}
          title={dirty ? "Save or discard the open skill first." : undefined}
          onClick={() => {
            controller.actions.newSkill();
            focusTarget.current = "name";
            nameRef.current?.focus();
          }}
        >
          New skill
        </Button>
      </div>
      {scope === "project" && (trust ?? state.trust) === "untrusted" && (
        <div className="key-line">
          <p>
            {trustable === false
              ? NO_PROJECT_SETTINGS_TO_TRUST
              : "Vibe will not use project skills until the folder is trusted."}
          </p>
          {onTrust !== undefined && (
            <Button
              data-testid="projects.skills-trust"
              shape="outlined"
              disabled={trustable === false}
              onClick={onTrust}
            >
              Trust this folder
            </Button>
          )}
        </div>
      )}
      {state.loading && (
        <p className="key-field-hint" role="status">
          Reading skills…
        </p>
      )}
      {state.error !== null && (
        <p className="key-problem" role="alert">
          {state.error}
        </p>
      )}
      {!state.loading && state.rows.length === 0 && (
        <EmptyState glyph="folder" small>
          <p>
            {scope === "project"
              ? "This project has no skills of its own yet."
              : "You have no skills of your own yet."}
          </p>
        </EmptyState>
      )}
      <ul
        className="own-skills-list"
        aria-label={scope === "personal" ? "Your skills" : "Project skills"}
      >
        {state.rows.map((row) => (
          <li key={row.name} data-item-id={row.name} aria-busy={state.pending.includes(row.name)}>
            <div className="own-skills-row">
              <div className="own-skills-row-text">
                <strong>{row.skillName}</strong>
                <p className="skills-description" title={row.description}>
                  {row.description}
                </p>
                {row.locked && <p className="key-field-hint">Set in Vibe's settings file</p>}
              </div>
              <div className="key-actions wrap">
                <Switch
                  data-testid={
                    scope === "personal" ? "settings.own-skill-toggle" : "projects.own-skill-toggle"
                  }
                  aria-label={`Use ${row.skillName}`}
                  aria-checked={row.enabled}
                  disabled={row.locked || state.pending.includes(row.name)}
                  title={row.locked ? "Set in Vibe's settings file" : undefined}
                  onClick={() => {
                    void controller.actions.enable(row.name, !row.enabled);
                  }}
                />
                <Button
                  data-testid={
                    scope === "personal" ? "settings.own-skill-edit" : "projects.own-skill-edit"
                  }
                  disabled={state.pending.includes(row.name)}
                  onClick={() => {
                    open(row.name);
                  }}
                >
                  Edit
                </Button>
                <LinkButton
                  data-testid={
                    scope === "personal" ? "settings.own-skill-delete" : "projects.own-skill-delete"
                  }
                  variant="danger"
                  disabled={state.pending.includes(row.name)}
                  onClick={() => {
                    remove(row.name);
                  }}
                >
                  Delete…
                </LinkButton>
              </div>
            </div>
            {state.rowErrors[row.name] !== undefined && (
              <p className="key-problem" role="alert">
                {state.rowErrors[row.name]}
              </p>
            )}
          </li>
        ))}
      </ul>
      {editor !== null && (
        <div className="own-skills-editor">
          <DocEditorView
            scope={`own-skill-${scope}`}
            title={editor.skill?.skillName ?? (editor.skill === null ? "New skill" : editor.name)}
            view={editor.view}
            editorLabel="Instructions"
            editorErrorId={
              editor.validation.body === null ? undefined : `own-skill-${scope}-body-error`
            }
            editorText={editor.body}
            dirty={dirty}
            reloadDiscardsDraft={false}
            valid={
              editor.validation.name === null &&
              editor.validation.description === null &&
              editor.validation.body === null
            }
            fields={
              <div className="own-skills-fields">
                {editor.skill === null ? (
                  <div className="key-field">
                    <label htmlFor={`own-skill-${scope}-name`}>Name</label>
                    <span className="key-field-row">
                      <input
                        ref={nameRef}
                        id={`own-skill-${scope}-name`}
                        data-testid={
                          scope === "personal"
                            ? "settings.own-skill-name"
                            : "projects.own-skill-name"
                        }
                        value={editor.name}
                        aria-invalid={editor.validation.name !== null}
                        aria-describedby={
                          editor.validation.name === null
                            ? undefined
                            : `own-skill-${scope}-name-error`
                        }
                        disabled={editor.view.busy !== "idle"}
                        onChange={(event) => {
                          controller.actions.type("name", event.target.value);
                        }}
                      />
                    </span>
                    {editor.validation.name !== null && (
                      <span
                        id={`own-skill-${scope}-name-error`}
                        className="key-problem"
                        role="alert"
                      >
                        {editor.validation.name}
                      </span>
                    )}
                  </div>
                ) : (
                  <p className="key-field">
                    Name <strong>{editor.skill.skillName}</strong>
                  </p>
                )}
                {editor.readOnlyReason === null ? (
                  <div className="key-field">
                    <label htmlFor={`own-skill-${scope}-description`}>Description</label>
                    <span className="key-field-row">
                      <input
                        ref={descriptionRef}
                        id={`own-skill-${scope}-description`}
                        data-testid={
                          scope === "personal"
                            ? "settings.own-skill-description"
                            : "projects.own-skill-description"
                        }
                        value={editor.description}
                        aria-invalid={editor.validation.description !== null}
                        aria-describedby={
                          editor.validation.description === null
                            ? `own-skill-${scope}-description-count`
                            : `own-skill-${scope}-description-count own-skill-${scope}-description-error`
                        }
                        disabled={editor.view.busy !== "idle"}
                        onChange={(event) => {
                          controller.actions.type("description", event.target.value);
                        }}
                      />
                    </span>
                    <span id={`own-skill-${scope}-description-count`} className="key-field-hint">
                      {Array.from(editor.description).length} of 1024
                    </span>
                    {editor.validation.description !== null && (
                      <span
                        id={`own-skill-${scope}-description-error`}
                        className="key-problem"
                        role="alert"
                      >
                        {editor.validation.description}
                      </span>
                    )}
                  </div>
                ) : (
                  <p className="key-field">
                    Description <span>{editor.description}</span>
                  </p>
                )}
                {editor.validation.body !== null && (
                  <p id={`own-skill-${scope}-body-error`} className="key-problem" role="alert">
                    {editor.validation.body}
                  </p>
                )}
              </div>
            }
            actions={{
              setDraft: (text) => {
                controller.actions.type("body", text);
              },
              review: () => {
                controller.actions.review();
              },
              discard,
              save,
              back: () => {
                controller.actions.back();
              },
              reload: () => controller.actions.reload(),
            }}
          />
          {editor.readOnlyReason !== null && (
            <div className="own-skills-readonly">
              <pre>{editor.body}</pre>
            </div>
          )}
          {editor.skill !== null && (
            <div className="own-skills-assets">
              <p>Files in this skill: {Object.keys(editor.skill.assets).length}</p>
              <ul>
                {Object.entries(editor.skill.assets).map(([path, content]) => (
                  <li key={path}>
                    <span className="mono">{path}</span>{" "}
                    <span className="key-field-hint">
                      {plural(
                        new TextEncoder().encode(typeof content === "string" ? content : "").length,
                        "byte",
                      )}
                    </span>
                  </li>
                ))}
              </ul>
            </div>
          )}
        </div>
      )}
    </section>
  );
}
