// Transcription: where a transcribed call's audio goes, and what crosses that address.
//
// **The disclosure sits inside the form, above the fields it is about.** The setting is small; that
// sentence says what making it means. Transcribing sends both parties' voices for as long as the call lasts,
// which is a materially bigger thing to agree to than writing a prompt — that sends one sentence an
// administrator typed, once.
//
// **Two kinds, and the choice between them is a disclosure choice.** One somebody else runs takes the
// audio off this machine. One this deployment runs takes it to the PBX's own runtime over loopback, and
// then on to whichever recogniser is named here — which may itself be off the machine, or may not be.
// So the sentence is shown per kind, before the form, and it changes when the kind does.
//
// **The sentences are the server's and are printed as they stand.** They describe what the code actually
// sends (`transcribers::TranscriberKind::sends`), so a copy written here would be free to drift from it.
//
// Nothing here turns transcription on. A Transcribe step in a flow is the only thing that does, and a
// flow without one sends nothing anywhere — which is why this page says so rather than offering a switch.

import { useEffect, useState } from "react";

import { api } from "../api/client";
import type { AiModel, TranscriberKind, TranscriberSettingsRead } from "../api/types";
import { Field } from "../components/Fields";
import { Icon } from "../components/Icon";
import { Confirm } from "../components/Modal";
import { Topbar } from "../components/Page";
import { toast, toastError } from "../components/Toasts";
import { Link } from "../router";
import {
  type TranscriberForm,
  blankTranscriberForm,
  formFor,
  modelsFor,
  transcriberProblem,
  transcriberSettings,
  transcriberWarning,
} from "../transcription";

export function Transcription() {
  const [read, setRead] = useState<TranscriberSettingsRead | null>(null);
  const [models, setModels] = useState<AiModel[]>([]);
  const [form, setForm] = useState<TranscriberForm>(() => blankTranscriberForm());
  const [saving, setSaving] = useState(false);
  const [removing, setRemoving] = useState(false);

  const load = async () => {
    try {
      const [answer, available] = await Promise.all([api.transcriber.get(), api.ai.models()]);
      setRead(answer);
      setModels(available);
      setForm(
        answer.transcriber
          ? formFor(answer.transcriber)
          : blankTranscriberForm(answer.runs_transcription),
      );
    } catch (error) {
      toastError(error);
    }
  };

  useEffect(() => {
    void load();
  }, []);

  const stored = read?.transcriber ?? null;
  const hasStoredSecret = stored?.has_secret ?? false;
  const runsTranscription = read?.runs_transcription ?? false;
  const problem = transcriberProblem(form, hasStoredSecret, runsTranscription);
  const warning = transcriberWarning(form, hasStoredSecret, stored?.kind ?? null);
  const describedKind = read?.kinds.find((kind) => kind.kind === form.kind) ?? null;
  const recogniser = read?.roles.find((role) => role.role === "speech_to_text") ?? null;
  const summariser = read?.roles.find((role) => role.role === "language_model") ?? null;

  const save = async () => {
    if (problem) return;
    setSaving(true);
    try {
      const answer = await api.transcriber.set(transcriberSettings(form));
      setRead(answer);
      setForm(
        answer.transcriber
          ? formFor(answer.transcriber)
          : blankTranscriberForm(answer.runs_transcription),
      );
      toast(stored ? "Transcriber saved" : "Transcriber set up");
    } catch (error) {
      toastError(error);
    } finally {
      setSaving(false);
    }
  };

  const remove = async () => {
    try {
      await api.transcriber.remove();
      setRemoving(false);
      await load();
      toast("Transcriber removed");
    } catch (error) {
      toastError(error);
    }
  };

  const chooseKind = (kind: TranscriberKind) => setForm({ ...form, kind });

  return (
    <>
      <Topbar
        title="Transcription"
        note={
          stored
            ? (stored.host ?? "Run by this PBX")
            : read
              ? "Not set up"
              : undefined
        }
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
          {/* Not a `Field`: that is a `<label>`, and a label around two buttons presses the first one
              whenever its text is clicked. */}
          <div className="field">
            <span className="label">Who transcribes</span>
            <div className="seg">
              {(read?.kinds ?? []).map((kind) => (
                <button
                  key={kind.kind}
                  type="button"
                  className={form.kind === kind.kind ? "on" : ""}
                  disabled={!kind.available}
                  onClick={() => chooseKind(kind.kind)}
                >
                  {kind.kind === "hosted" ? "This PBX" : "A service somebody else runs"}
                </button>
              ))}
            </div>
            <span className="hint">
              {runsTranscription
                ? "This PBX hears the call with one of this organisation's own recognisers, or a model it loads itself, and needs no address and no secret. A service somebody else runs holds its own credentials and its own recogniser."
                : "This deployment was installed without the voice runtime, so it cannot transcribe a call itself yet. Whoever operates it adds the voice layer to the stack; until then a transcriber has to be a service somebody else runs."}
            </span>
          </div>
          {/* The disclosure, before the fields it is about, so it is read before anything is typed
              rather than after. The server's own sentences, for the kind currently chosen. */}
          <div className="notice warn">
            <Icon name="warning" />
            {describedKind ? (
              <div className="stack-tight">
                <span>
                  On a call a flow transcribes, this is sent <b>{describedKind.sends}</b>
                  {stored?.host ? (
                    <>
                      {" "}
                      It goes to <span className="mono">{stored.host}</span>.
                    </>
                  ) : null}
                </span>
                <span>
                  Asking for a summary sends <b>{describedKind.summary_sends}</b>
                </span>
              </div>
            ) : (
              <span>Reading what a transcribed call would send…</span>
            )}
          </div>
          {form.kind === "endpoint" ? (
            <>
              <Field
                label="Address"
                hint="The WebSocket address the media engine streams a copy of the call's audio to: both parties, interleaved, so a transcript can say who said what. wss:// anywhere, or ws:// only to a loopback address written out."
              >
                <input
                  className="input mono"
                  type="text"
                  value={form.endpoint}
                  placeholder="wss://transcribe.example.com/calls"
                  onChange={(event) => setForm({ ...form, endpoint: event.target.value })}
                />
              </Field>
              <Field
                label="Secret"
                hint={
                  hasStoredSecret
                    ? "Stored. Leave blank to keep it; type a new one to replace it. It cannot be read back."
                    : "What the transcriber proves itself with when it posts a transcript back. It cannot be read back once saved."
                }
              >
                <input
                  className="input mono"
                  type="password"
                  value={form.secret}
                  autoComplete="new-password"
                  placeholder={hasStoredSecret ? "Unchanged" : ""}
                  onChange={(event) => setForm({ ...form, secret: event.target.value })}
                />
              </Field>
            </>
          ) : (
            <>
              <Field
                label="What hears the call"
                hint={recogniser ? recogniser.sends : undefined}
              >
                <select
                  className="select"
                  value={form.speechToText}
                  onChange={(event) =>
                    setForm({
                      ...form,
                      speechToText: event.target.value,
                      // Choosing one clears the other: the server refuses both, and a form that let an
                      // administrator fill in two and then refused the save would be the wrong place to
                      // say so.
                      localSpeechToText: event.target.value ? "" : form.localSpeechToText,
                    })
                  }
                >
                  <option value="">A model the runtime loads itself</option>
                  {recogniser
                    ? modelsFor(models, recogniser).map((model) => (
                        <option key={model.id} value={model.id}>
                          {model.name} ({model.provider_name})
                        </option>
                      ))
                    : null}
                </select>
              </Field>
              {form.speechToText ? null : (
                <Field
                  label="The model the runtime loads"
                  hint={
                    recogniser
                      ? `${recogniser.sends_when_local} It is only available where the runtime image was built with the local models.`
                      : undefined
                  }
                >
                  <input
                    className="input mono"
                    type="text"
                    value={form.localSpeechToText}
                    placeholder="small"
                    onChange={(event) =>
                      setForm({ ...form, localSpeechToText: event.target.value })
                    }
                  />
                </Field>
              )}
              <Field
                label="What writes a summary"
                hint={
                  summariser
                    ? `${summariser.sends} Choose none and nothing is ever sent to one.`
                    : undefined
                }
              >
                <select
                  className="select"
                  value={form.languageModel}
                  onChange={(event) => setForm({ ...form, languageModel: event.target.value })}
                >
                  <option value="">No summaries</option>
                  {summariser
                    ? modelsFor(models, summariser).map((model) => (
                        <option key={model.id} value={model.id}>
                          {model.name} ({model.provider_name})
                        </option>
                      ))
                    : null}
                </select>
              </Field>
            </>
          )}
          {warning ? (
            <div className="notice warn">
              <Icon name="warning" />
              <span>{warning}</span>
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
        </div>
        <span className="hint" style={{ maxWidth: 760 }}>
          Setting this up does not transcribe anything on its own. A call is transcribed only where the{" "}
          <Link to="/flows">flow</Link> it ran through has a transcribe step in it; a flow without one
          sends nothing anywhere, and there is no setting that turns transcription on for calls
          generally.
        </span>
      </div>
      {removing ? (
        <Confirm
          title="Remove the transcriber?"
          confirm="Remove"
          onClose={() => setRemoving(false)}
          onConfirm={() => void remove()}
          message="Calls stop being transcribed: a flow's transcribe step takes its failed port and the call carries on as it would with the step removed. Transcripts already stored are kept."
        />
      ) : null}
    </>
  );
}
