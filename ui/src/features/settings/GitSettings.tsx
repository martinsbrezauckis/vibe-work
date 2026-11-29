/** Git identity in app settings, read and explicitly saved through the core; mounted by SettingsPage. */
import { TEXT } from "../../vocabulary";
import { GithubReadsSettings } from "./GithubReadsSettings";
import { Button } from "../../components/Controls";
import { ACT_SAVE } from "./actionLabels";
import { useEffect } from "react";
import { useStore } from "../../state/createStore";
import { gitIdentityFor, validIdentity } from "../../state/gitIdentity";
import { GitIdentityFields } from "../git/GitIdentityFields";
import { useApp } from "../shell/AppContext";

function IdentitySettings({ identity }: { identity: ReturnType<typeof gitIdentityFor> }) {
  const state = useStore(identity.store, (s) => s);
  useEffect(() => {
    void identity.load();
  }, [identity]);
  const empty = state.draft.name.trim() === "" && state.draft.email.trim() === "";
  return (
    <section aria-labelledby="git-settings-title">
      <h3 id="git-settings-title">Git</h3>
      <div data-setting="git-identity">
        {state.view?.source === "global" && (
          <p className="key-line">
            {`From Git’s settings: ${state.view.identity.name} · ${state.view.identity.email}`}
          </p>
        )}
        <GitIdentityFields
          identity={state.draft}
          onChange={identity.edit}
          disabled={state.busy || state.view === null}
        />

        <div className="set-actions">
          <Button
            type="button"
            data-testid="settings.git-identity-save"
            variant="primary"
            shape="outlined"
            disabled={state.busy || state.view === null || (!empty && !validIdentity(state.draft))}
            onClick={() => void identity.save()}
          >
            {state.busy ? TEXT.queueEditSaving : ACT_SAVE}
          </Button>
        </div>
        {state.saved && (
          <p className="key-line" role="status">
            Saved in Vibe Work for new repositories.
          </p>
        )}
        {state.error !== null && (
          <p className="key-problem" role="alert">
            {state.error}
          </p>
        )}
      </div>
      <GithubReadsSettings />
    </section>
  );
}

/** The app-wide Git section needs no open session or repository. */
export function GitSettings() {
  const { core } = useApp();
  return core === null ? null : <IdentitySettings identity={gitIdentityFor(core)} />;
}
