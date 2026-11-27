// The translator the deployment provides for every organisation: what a call reaches in an organisation that
// has none of its own. An organisation's own always comes first, unless the operator turns that off here.
//
// **Nothing translates a call yet.** This only sets where the translator is. Reached at an endpoint, with a
// secret that is required the first time and write-only after, because it serves every organisation's calls.
// An organisation sees whether it may add its own, and not where this one is.

import { type FormEvent, useCallback, useEffect, useState } from "react";
import { api } from "../api/client";
import type { DeploymentTranslator } from "../api/types";
import { SwitchRow } from "../components/Fields";
import { Icon } from "../components/Icon";
import { Confirm } from "../components/Modal";
import { Topbar } from "../components/Page";
import { toast, toastError } from "../components/Toasts";
import { TranslatorFields } from "../components/TranslatorFields";
import {
  SAMPLE_RATES,
  type DeploymentTranslatorForm,
  blankDeploymentTranslatorForm,
  deploymentTranslatorFormFor,
  deploymentTranslatorProblem,
  deploymentTranslatorSettings,
} from "../translators";

/** What the setting does, in one sentence. */
export const ORGANISATION_TRANSLATORS_HINT =
  "When this is off, this translator is the only one any organisation uses: an organisation cannot set its own, and one it already has is kept but not used.";

export function TranslatorPage() {
  const [stored, setStored] = useState<DeploymentTranslator | null | undefined>(undefined);
  const [removing, setRemoving] = useState(false);

  const load = useCallback(async () => {
    try {
      setStored(await api.operator.translator.get());
    } catch (error) {
      toastError(error);
    }
  }, []);

  useEffect(() => {
    void load();
  }, [load]);

  const remove = async () => {
    try {
      await api.operator.translator.remove();
      setStored(null);
      setRemoving(false);
      toast("The translator is removed");
    } catch (error) {
      setRemoving(false);
      toastError(error);
    }
  };

  return (
    <>
      <Topbar title="Translator" note={stored ? stored.host : stored === null ? "Not set up" : undefined} />
      <div className="page">
        {stored === undefined ? (
          <div className="loading">Loading…</div>
        ) : (
          <div className="card panel stack" style={{ maxWidth: 720 }}>
            <div className="panel-head">
              <h2>The translator every organisation may reach</h2>
            </div>
            <div className="notice info">
              <Icon name="speech" />
              <span>
                <b>Nothing translates a call yet.</b> {providedNotice(stored)}
              </span>
            </div>
            <TranslatorForm stored={stored} onSaved={setStored} onRemove={stored ? () => setRemoving(true) : null} />
          </div>
        )}
      </div>
      {removing ? (
        <Confirm
          title="Remove the translator?"
          message="Its secret goes with it, and so does the setting that limits organisations to it. While organisations may not add their own translator, removing it is refused."
          confirm="Remove"
          onConfirm={() => void remove()}
          onClose={() => setRemoving(false)}
        />
      ) : null}
    </>
  );
}

/** What the page says the translator does, before anything is set up and once it is. */
export function providedNotice(stored: DeploymentTranslator | null): string {
  const rule =
    "An organisation's own translator comes first while it may have one; this one is reached when it has none. An organisation sees whether it may add its own, and not where this one is.";
  if (stored === null) return `None is set. ${rule}`;
  return `Once something uses it, both parties' voices on every call that reaches it are heard at ${stored.host}, whichever organisation they called. ${rule}`;
}

function TranslatorForm({
  stored,
  onSaved,
  onRemove,
}: {
  stored: DeploymentTranslator | null;
  onSaved: (translator: DeploymentTranslator) => void;
  onRemove: (() => void) | null;
}) {
  const [form, setForm] = useState<DeploymentTranslatorForm>(() =>
    stored ? deploymentTranslatorFormFor(stored) : blankDeploymentTranslatorForm(),
  );
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const problem = deploymentTranslatorProblem(form, stored?.has_secret ?? false);

  const submit = async (event: FormEvent) => {
    event.preventDefault();
    if (problem) return;
    setBusy(true);
    setError(null);
    try {
      const saved = await api.operator.translator.set(deploymentTranslatorSettings(form));
      setForm({ ...form, secret: "" });
      onSaved(saved);
      toast("Translator saved");
    } catch (failure) {
      // A missing master key (409) or a setting the server refuses (422) is said here, and what was typed
      // stays for another try.
      setError(failure instanceof Error ? failure.message : String(failure));
    } finally {
      setBusy(false);
    }
  };

  return (
    <form className="stack" onSubmit={submit}>
      <TranslatorFields
        form={form}
        onChange={setForm}
        rates={SAMPLE_RATES}
        hasStoredSecret={stored?.has_secret ?? false}
        secretHint="Required: it serves every organisation's calls, and it is what proves it is the translator that was configured. It cannot be read back once saved."
      />
      <SwitchRow
        label="Organisations may add their own translator"
        hint={ORGANISATION_TRANSLATORS_HINT}
        on={form.organisationsMayAdd}
        onChange={(on) => setForm({ ...form, organisationsMayAdd: on })}
      />
      {error ? (
        <div className="notice warn" role="alert">
          <Icon name="warning" />
          <span>{error}</span>
        </div>
      ) : null}
      <div className="panel-foot" style={{ alignItems: "center" }}>
        <span className="faint" style={{ marginRight: "auto", fontSize: 12.5 }}>
          {problem}
        </span>
        {onRemove ? (
          <button className="btn danger" type="button" onClick={onRemove}>
            Remove
          </button>
        ) : null}
        <button className="btn primary" type="submit" disabled={busy || problem !== null}>
          {stored ? "Save" : "Set up"}
        </button>
      </div>
    </form>
  );
}
