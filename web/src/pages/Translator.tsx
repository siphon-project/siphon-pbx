// Translator: the service a later flow step will dial with both parties of a connected call, and where it is.
//
// **Nothing translates a call yet, and the page says so.** This is only the setting. There is no switch that
// turns translation on: a flow step will, once it exists, and a flow without one sends nothing anywhere.
//
// Both parties' voices cross the address once something uses it, so the same rule the transcriber's has holds
// here: wss:// anywhere, or ws:// only to a loopback address written out. The operator may provide a
// translator for every organisation; this organisation's own comes first while the operator lets it have one,
// and is kept but not used while the operator does not.

import { useEffect, useState } from "react";

import { api } from "../api/client";
import type { TranslatorSettingsRead } from "../api/types";
import { Icon } from "../components/Icon";
import { Confirm } from "../components/Modal";
import { Topbar } from "../components/Page";
import { toast, toastError } from "../components/Toasts";
import { TranslatorFields } from "../components/TranslatorFields";
import {
  type TranslatorForm,
  blankTranslatorForm,
  mayAddTranslator,
  translatorFormFor,
  translatorProblem,
  translatorSettings,
  whoseTranslator,
} from "../translators";

export function TranslatorPage() {
  const [read, setRead] = useState<TranslatorSettingsRead | null>(null);
  const [form, setForm] = useState<TranslatorForm>(() => blankTranslatorForm());
  const [saving, setSaving] = useState(false);
  const [removing, setRemoving] = useState(false);

  const show = (answer: TranslatorSettingsRead) => {
    setRead(answer);
    setForm(answer.translator ? translatorFormFor(answer.translator) : blankTranslatorForm());
  };

  const load = async () => {
    try {
      show(await api.translator.get());
    } catch (error) {
      toastError(error);
    }
  };

  useEffect(() => {
    void load();
  }, []);

  const stored = read?.translator ?? null;
  const provided = read?.provided ?? null;
  const rates = read?.sample_rates ?? [];
  const mayAdd = mayAddTranslator(provided);
  const problem = translatorProblem(form, rates);

  const save = async () => {
    if (problem || !mayAdd) return;
    setSaving(true);
    try {
      show(await api.translator.set(translatorSettings(form)));
      toast(stored ? "Translator saved" : "Translator set up");
    } catch (error) {
      toastError(error);
    } finally {
      setSaving(false);
    }
  };

  const remove = async () => {
    try {
      await api.translator.remove();
      setRemoving(false);
      await load();
      toast("Translator removed");
    } catch (error) {
      toastError(error);
    }
  };

  return (
    <>
      <Topbar
        title="Translator"
        note={stored ? stored.host : read ? "Not set up" : undefined}
        actions={
          stored ? (
            <button className="btn danger" type="button" onClick={() => setRemoving(true)}>
              Remove
            </button>
          ) : undefined
        }
      />
      <div className="page stack">
        <div className="card panel stack" style={{ maxWidth: 760 }}>
          <div className="notice info">
            <Icon name="speech" />
            <span>
              <b>Nothing translates a call yet.</b> A translator is a service the media engine will dial with both
              parties of a connected call. This page only sets where it is; the flow step that starts one comes
              later.
            </span>
          </div>
          {read ? <span className="hint">{whoseTranslator(stored, provided)}</span> : null}
          {mayAdd ? (
            <>
              <TranslatorFields
                form={form}
                onChange={setForm}
                rates={rates}
                hasStoredSecret={stored?.has_secret ?? false}
                secretHint="What the translator proves itself with. It cannot be read back once saved."
              />
              {stored && !stored.has_secret ? (
                <div className="notice warn">
                  <Icon name="warning" />
                  <span>No secret is stored, so nothing can tell this translator from a stranger's. Set one before anything uses it.</span>
                </div>
              ) : null}
              <div className="panel-foot" style={{ marginTop: 4, alignItems: "center" }}>
                <span className="faint" style={{ marginRight: "auto", fontSize: 12.5 }}>
                  {problem}
                </span>
                <button
                  className="btn primary"
                  type="button"
                  disabled={saving || problem !== null}
                  onClick={() => void save()}
                >
                  {stored ? "Save" : "Set up"}
                </button>
              </div>
            </>
          ) : (
            <div className="notice warn">
              <Icon name="warning" />
              <span>
                The operator lets organisations use only the translator it provides, so this organisation cannot set
                one of its own. {stored ? "The one it has is kept, and used again if the operator allows it." : ""}
              </span>
            </div>
          )}
        </div>
      </div>
      {removing ? (
        <Confirm
          title="Remove the translator?"
          confirm="Remove"
          onClose={() => setRemoving(false)}
          onConfirm={() => void remove()}
          message="Its address and secret are deleted. Nothing translates a call yet, so no call changes."
        />
      ) : null}
    </>
  );
}
