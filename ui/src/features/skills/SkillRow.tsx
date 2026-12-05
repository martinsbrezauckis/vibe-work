/**
 * One skill's disclosure and actions. Install… and Update to vN… open the row's detail with the install offer
 * (`InstallOffer`): its button installs exactly what it shows. Shared controls own their appearance; the
 * skills store and its offer flow own changes and focus.
 * An installed row shows when its skill file last changed (the core's `modifiedAt`; none for built-in, plugin and
 * catalog rows).
 * Depends on: Controls, InstallOffer, the skills hooks, vocabulary. Called by: SkillsPage.
 */
import { builtinSkillText } from "../../state/builtinToolsText";
import { pluginAttribution } from "../../state/pluginText";
import { useRef } from "react";
import { Badge, Button, LinkButton, RowDisclosure, Switch } from "../../components/Controls";
import { Markdown } from "../../components/markdown/Markdown";
import { PathText } from "../../components/PathText";
import { Icon } from "../../components/Icon";
import type { SkillRow as Row } from "../../protocol/core";
import { useApp } from "../shell/AppContext";
import { term, TEXT, wording } from "../../vocabulary";
import { SKILLS_BUSY } from "../../state/skills";
import { ownSkillsFor } from "../../state/ownSkills";
import { summarize } from "../../state/sessionSummary";
import { InstallOffer, useOfferFocus } from "../connectors/InstallOffer";
import { useSkillOffers, useSkills } from "./hooks";
const SOURCES: Readonly<Record<string, string>> = {
  builtin: "Built-in",
  user: "Yours",
  project: term("workNames", "projectTab").name,
  session: TEXT.thisSession,
  plugin: "Plugin",
  catalog: "Catalog",
};

/** When the skill file last changed: the date, with the full date and time as the title. */
function Changed({ ms }: { ms: number }) {
  const at = new Date(ms);
  return (
    <time
      className="cmuted"
      data-testid="skills.modified"
      dateTime={at.toISOString()}
      title={at.toLocaleString(undefined, { dateStyle: "medium", timeStyle: "short" })}
    >
      {wording(TEXT.skillChanged, {
        date: at.toLocaleDateString(undefined, { dateStyle: "medium" }),
      })}
    </time>
  );
}

/** A name opens the full description, versions and source below its row. */
export function SkillRow({ row }: { row: Row }) {
  const { skills, core, shell, projects, toasts } = useApp();
  const display = builtinSkillText(row);
  const name = display?.name ?? row.name;
  const plugin = pluginAttribution(row.pluginName);
  const s = useSkills((state) => state);
  const expanded = s.expanded.includes(row.name);
  const pending = s.pending.length > 0;
  const disabled = row.locked || s.view?.busy === true || pending;
  const reason = row.lockReason ?? (s.view?.busy ? SKILLS_BUSY : undefined);
  const detail = s.details[row.name];
  const id = `skill-detail-${encodeURIComponent(row.name)}`;
  const offer = useSkillOffers((o) => o.open[row.name]);
  const problem = useSkillOffers((o) => o.problems[row.name]);
  const focus = useSkillOffers((o) => o.focus);
  const opener = useRef<HTMLButtonElement>(null);
  const editableOwn =
    row.installed &&
    row.skillId === null &&
    (row.source === "user" || row.source === "project") &&
    row.scope !== "session" &&
    row.scope !== "remote" &&
    row.lockReason !== "Managed by this chat" &&
    row.lockReason !== "Managed remotely";
  const openOwn = (): void => {
    if (core === null) return;
    const openInScope = async (projectRoot: string | null, show: () => void): Promise<void> => {
      const own = ownSkillsFor(core, projectRoot);
      await own.actions.load();
      const { rows, error } = own.store.get();
      if (error === null) {
        const matches = rows.filter((skill) => skill.skillName === row.name);
        if (matches.length === 1) {
          const matched = matches[0];
          if (matched !== undefined) await own.actions.open(matched.name);
        } else {
          toasts.push({
            kind: "error",
            bellKind: "failure",
            text: "Choose the skill from the list. This Tools row does not identify one local folder.",
          });
        }
      }
      show();
    };
    if (row.source === "user") {
      void openInScope(null, () => {
        shell.actions.openSettings("instructions", "own-skills");
      });
      return;
    }
    const selected = shell.store.get().selected;
    const entry = selected === null ? undefined : core.store.get().sessions[selected];
    const folder =
      entry === undefined
        ? shell.store.get().newFolder
        : summarize(entry, core.store.get().stuck).cwd;
    const project = projects?.groups.store
      .get()
      .data?.projects.find((item) => item.mainFolder === folder);
    if (folder === null || project === undefined || projects === null) {
      toasts.push({
        kind: "error",
        bellKind: "failure",
        text: "Choose the project's main folder to edit this skill.",
      });
      return;
    }
    void openInScope(folder, () => {
      projects.openSettings(project.id);
      void projects.open();
    });
  };
  useOfferFocus(focus, row.name, "opener", opener);
  return (
    <article className="ui-list-row skills-row" data-item-id={row.name}>
      <div className="skills-row-main">
        <div className="skills-row-text">
          <div className="skills-row-title">
            <span className="skills-name">
              <RowDisclosure
                data-testid="skills.disclose"
                data-skill-name={row.name}
                aria-label={plugin === "" ? undefined : name + plugin}
                aria-expanded={expanded}
                aria-controls={id}
                onClick={() => void skills?.actions.disclose(row.name)}
              >
                <Icon name={expanded ? "chevron-down" : "chevron-right"} size={14} />
                <span>
                  {name}
                  {plugin === "" ? null : <span className="cmuted">{plugin}</span>}
                </span>
              </RowDisclosure>
            </span>
            {row.source === null ? null : <Badge>{SOURCES[row.source]}</Badge>}
          </div>
          <p className="skills-description">{display?.description ?? row.description}</p>
          {row.lockReason === null ? null : <p className="cmuted">{row.lockReason}</p>}
        </div>
        <div className="skills-actions">
          {typeof row.modifiedAt === "number" ? <Changed ms={row.modifiedAt} /> : null}
          {(row.installedVersion ?? row.latestVersion) !== null ? (
            <span className="cmuted">v{row.installedVersion ?? row.latestVersion}</span>
          ) : null}
          {row.installed ? (
            <>
              {row.updateAvailable && row.latestVersion !== null && offer === undefined ? (
                <Button
                  data-testid="skills.update"
                  ref={opener}
                  shape="outlined"
                  disabled={disabled}
                  title={reason}
                  onClick={() => void skills?.actions.offerUpdate(row.name)}
                >
                  Update to v{row.latestVersion}…
                </Button>
              ) : null}
              <Switch
                data-testid="skills.toggle"
                aria-label={`Use ${row.name}`}
                aria-checked={row.enabled === true}
                disabled={disabled || row.enabled === null}
                title={reason}
                onClick={() =>
                  void skills?.actions.change(
                    { op: "setEnabled", name: row.name, enabled: !row.enabled },
                    row.name,
                  )
                }
              />
              {editableOwn && (
                <LinkButton data-testid="skills.edit-own" onClick={openOwn}>
                  Edit…
                </LinkButton>
              )}
              {row.skillId === null ? null : (
                <LinkButton
                  data-testid="skills.remove"
                  variant="danger"
                  disabled={disabled}
                  title={reason}
                  onClick={() => skills?.actions.showRemove(row.name)}
                >
                  Remove…
                </LinkButton>
              )}
            </>
          ) : s.view?.authenticated && row.skillId !== null && offer === undefined ? (
            <Button
              data-testid="skills.install"
              ref={opener}
              shape="outlined"
              disabled={disabled}
              title={reason ?? "For all projects"}
              onClick={() => void skills?.actions.offerInstall(row.name)}
            >
              Install…
            </Button>
          ) : null}
        </div>
      </div>
      {s.errors[row.name] === undefined ? null : (
        <p className="key-problem" role="alert">
          {s.errors[row.name]}
        </p>
      )}
      {problem === undefined ? null : (
        <p className="key-problem" role="alert" data-testid="skills.offer-problem">
          {problem}
        </p>
      )}
      {offer !== undefined ? (
        <div className="skills-detail" id={id}>
          <InstallOffer
            testId="skills.offer"
            open={offer}
            focus={focus}
            onConfirm={() => void skills?.actions.confirmOffer(row.name)}
            onCancel={() => {
              skills?.actions.cancelOffer(row.name);
            }}
          />
        </div>
      ) : expanded ? (
        <div className="skills-detail" id={id}>
          <p>{display?.description ?? detail?.description ?? row.description}</p>
          {display ? (
            <p className="cmuted">
              <code>{row.name}</code>
            </p>
          ) : null}
          <p className="cmuted">
            Source: {row.source === null ? "Unavailable" : SOURCES[row.source]}
          </p>
          {s.detailLoading.includes(row.name) ? (
            <p role="status" className="cmuted">
              Reading skill details…
            </p>
          ) : null}
          {detail?.locations.map((location) => (
            <p className="cmuted" key={location}>
              <PathText path={location} />
            </p>
          ))}
          {detail?.versions.length ? (
            <p className="cmuted">Versions: {detail.versions.join(", ")}</p>
          ) : null}
          {detail?.body ? (
            <div className="a-msg">
              <Markdown source={detail.body} />
            </div>
          ) : null}
        </div>
      ) : null}
    </article>
  );
}
