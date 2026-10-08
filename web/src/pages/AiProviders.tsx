// Where an organisation configures its own AI providers, the voices on them, and the recognisers and
// language models on them.
//
// Two things this page has to be honest about, because nothing else in the product is:
//   * what leaves the machine, which is no longer one sentence — speaking sends text an administrator
//     typed, recognising sends the CALLERS' OWN VOICES, and a language model sends what was said. Those
//     are three different things to agree to and they are said separately, in the provider's own row and
//     again before anything is set up;
//   * that none of it is required — a PBX with no provider records and uploads prompts as it always did.
//
// The sentences about what is sent come from the server (`AiCapabilityDescription.sends`), not from here.
// A claim about what leaves the machine that lives in the browser drifts from the code that builds the
// request, and this is the one claim in the product that must not.
//
// Nothing on this page turns anything on. A recogniser is used by a call only where that call's flow has
// a Transcribe step in it, which is the opt-in; there is no setting here or anywhere else that transcribes
// calls generally.

import { type FormEvent, useCallback, useEffect, useState } from "react";
import { api } from "../api/client";
import type { AiCapability, AiModel, AiProvider, AiProviderKindDescription, AiVoice } from "../api/types";
import { Field } from "../components/Fields";
import { Icon } from "../components/Icon";
import { Confirm, Modal } from "../components/Modal";
import { Empty, Topbar } from "../components/Page";
import { toast, toastError } from "../components/Toasts";
import { useViewing, whyReadOnly } from "../view";
import {
  type AiModelForm,
  type AiProviderForm,
  type AiVoiceForm,
  blankModelForm,
  blankProviderForm,
  blankVoiceForm,
  CAPABILITIES,
  capabilitiesOf,
  capabilityLabel,
  capabilityUrl,
  hostingLabel,
  HOSTINGS,
  kindLabel,
  kindServes,
  mayCarryAKey,
  MODEL_CAPABILITIES,
  modelForm,
  modelProblems,
  modelSendsCallContent,
  modelSettings,
  needsAVoiceIdentifier,
  PROVIDER_KINDS,
  providerForm,
  providerProblems,
  providerSettings,
  speechUrl,
  takesALanguage,
  usedWhen,
  voiceForm,
  voiceProblems,
  voiceSettings,
} from "../aiProviders";

export function AiProviders() {
  const [kinds, setKinds] = useState<AiProviderKindDescription[]>([]);
  const [providers, setProviders] = useState<AiProvider[] | null>(null);
  const [voices, setVoices] = useState<AiVoice[] | null>(null);
  const [models, setModels] = useState<AiModel[] | null>(null);
  const [editingProvider, setEditingProvider] = useState<{ stored: AiProvider | null } | null>(null);
  const [editingVoice, setEditingVoice] = useState<{ stored: AiVoice | null } | null>(null);
  const [editingModel, setEditingModel] = useState<{ stored: AiModel | null } | null>(null);
  const [removingProvider, setRemovingProvider] = useState<AiProvider | null>(null);
  const [removingVoice, setRemovingVoice] = useState<AiVoice | null>(null);
  const [removingModel, setRemovingModel] = useState<AiModel | null>(null);

  const load = useCallback(async () => {
    try {
      const [foundKinds, foundProviders, foundVoices, foundModels] = await Promise.all([
        api.ai.kinds(),
        api.ai.providers(),
        api.ai.voices(),
        api.ai.models(),
      ]);
      setKinds(foundKinds);
      setProviders(foundProviders);
      setVoices(foundVoices);
      setModels(foundModels);
    } catch (error) {
      setProviders([]);
      setVoices([]);
      setModels([]);
      toastError(error);
    }
  }, []);

  useEffect(() => {
    void load();
  }, [load]);

  const removeProvider = async (provider: AiProvider) => {
    try {
      await api.ai.removeProvider(provider.id);
      toast(`“${provider.name}” removed`);
      await load();
    } catch (error) {
      toastError(error);
    }
  };

  const removeVoice = async (voice: AiVoice) => {
    try {
      await api.ai.removeVoice(voice.id);
      toast(`“${voice.name}” removed`);
      await load();
    } catch (error) {
      toastError(error);
    }
  };

  const removeModel = async (model: AiModel) => {
    try {
      await api.ai.removeModel(model.id);
      toast(`“${model.name}” removed`);
      await load();
    } catch (error) {
      toastError(error);
    }
  };

  const loaded = providers !== null && voices !== null && models !== null;
  // Whether anything configured would send something off a call rather than something typed here. It is
  // read off the server's own description of each provider's capabilities, and it is what decides whether
  // this page shows the stronger notice.
  // A model set up only for drafting flows sends none, and must not raise it.
  const sendsCallContent = loaded && models.some((model) => modelSendsCallContent(model, kinds));

  return (
    <>
      <Topbar
        title="AI providers"
        note={
          loaded
            ? `${providers.length} configured, ${voices.length} ${voices.length === 1 ? "voice" : "voices"}, ${models.length} ${models.length === 1 ? "model" : "models"}`
            : undefined
        }
        actions={
          <button className="btn primary" type="button" onClick={() => setEditingProvider({ stored: null })}>
            <Icon name="plus" size={14} strokeWidth={1.8} />
            Add a provider
          </button>
        }
      />
      <div className="page stack">
        <div className="notice info">
          <Icon name="lock" />
          <span>
            Nothing here is required, and a PBX with no provider records and uploads prompts exactly as it always did. A
            provider can be set up for four different things, and <b>what leaves this machine is not the same for each
            of them</b>: speaking a prompt sends the text you type, recognising speech sends the recorded audio of a call,
            a language model sends what was said on it, and drafting a call flow sends what you type in the copilot
            beside this organisation's directory. Each is listed with the address it goes to, below and again when you
            set one up. A prompt that has been written is stored here like any other, so playing it needs no network at
            all.
            <br />
            <br />
            Setting something up here does not start it. A recogniser and a language model are used only by a call whose
            flow has a <b>Transcribe</b> step in it, and putting that step in a flow is what turns it on — for that flow
            and no other. A model for drafting call flows is used only when someone asks the copilot for a draft, and no
            call ever reaches it.
          </span>
        </div>
        {sendsCallContent ? (
          <div className="notice warn">
            <Icon name="warning" />
            <span>
              <b>This organisation has something set up that sends call content off this machine.</b> It is used only by a
              call whose flow has a <b>Transcribe</b> step in it — putting that step in a flow is what turns it on, for
              that flow and no other. There is no setting here, or anywhere else, that transcribes calls generally, and a
              flow without the step sends nothing. What each one sends, and where, is in the table below.
            </span>
          </div>
        ) : null}

        <div className="card table-card">
          {!loaded ? (
            <div className="loading">Loading…</div>
          ) : providers.length === 0 ? (
            <Empty title="No providers configured">
              <span>
                A provider is an endpoint and a key. It can be a service on the internet, or an OpenAI-compatible endpoint
                on your own hardware, which is configured the same way with an address of its own.
              </span>
            </Empty>
          ) : (
            <table className="table">
              <thead>
                <tr>
                  <th>Provider</th>
                  <th style={{ width: 150 }}>Interface</th>
                  <th style={{ width: 180 }}>Reached at</th>
                  <th>Can be set up for</th>
                  <th style={{ width: 100 }}>Key</th>
                  <th style={{ width: 130 }}>Set up</th>
                  <th />
                </tr>
              </thead>
              <tbody>
                {providers.map((provider) => (
                  <tr key={provider.id}>
                    <td style={{ fontWeight: 500 }}>
                      <span className="stack-tight" style={{ gap: 0 }}>
                        <span>{provider.name}</span>
                        <span className="faint" style={{ fontSize: 11.5 }}>
                          {hostingLabel(provider.hosting)}
                        </span>
                      </span>
                    </td>
                    <td className="muted">{kindLabel(provider.kind)}</td>
                    <td className="mono faint" style={{ fontSize: 12 }}>
                      {provider.endpoint_host}
                    </td>
                    <td>
                      <span className="stack-tight" style={{ gap: 3 }}>
                        {provider.capabilities.map((capability) => (
                          <span key={capability.capability} style={{ fontSize: 11.5 }}>
                            <span className={capability.sends_call_content ? "pill warn" : "pill idle"}>
                              {capabilityLabel(capability.capability)}
                            </span>{" "}
                            <span className="faint">sends {capability.sends}</span>
                          </span>
                        ))}
                      </span>
                    </td>
                    <td>
                      {provider.has_api_key ? (
                        <span className="pill ok">set</span>
                      ) : (
                        <span className="pill idle">none</span>
                      )}
                    </td>
                    <td className="muted" style={{ fontSize: 12 }}>
                      {provider.voices + provider.models === 0 ? (
                        <span className="faint">nothing yet</span>
                      ) : (
                        [
                          provider.voices > 0 ? `${provider.voices} voice${provider.voices === 1 ? "" : "s"}` : null,
                          provider.models > 0 ? `${provider.models} model${provider.models === 1 ? "" : "s"}` : null,
                        ]
                          .filter(Boolean)
                          .join(", ")
                      )}
                    </td>
                    <td className="actions">
                      <button className="link" type="button" onClick={() => setEditingProvider({ stored: provider })}>
                        Change
                      </button>
                      <button
                        className="link danger"
                        style={{ marginLeft: 14 }}
                        type="button"
                        onClick={() => setRemovingProvider(provider)}
                      >
                        Remove
                      </button>
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          )}
        </div>

        <div className="section-title">Voices</div>
        <div className="card table-card">
          {!loaded ? (
            <div className="loading">Loading…</div>
          ) : voices.length === 0 ? (
            <Empty title="No voices set up">
              <span>
                A voice is a name of your own over a provider's model. It is what you pick in the prompt editor when you
                write a prompt instead of recording one.
              </span>
            </Empty>
          ) : (
            <table className="table">
              <thead>
                <tr>
                  <th>Voice</th>
                  <th style={{ width: 180 }}>Provider</th>
                  <th style={{ width: 200 }}>Model</th>
                  <th style={{ width: 220 }}>Voice identifier</th>
                  <th />
                </tr>
              </thead>
              <tbody>
                {voices.map((voice) => (
                  <tr key={voice.id}>
                    <td style={{ fontWeight: 500 }}>{voice.name}</td>
                    <td className="muted">{voice.provider_name}</td>
                    <td className="mono faint" style={{ fontSize: 12 }}>
                      {voice.model}
                    </td>
                    <td className="mono faint" style={{ fontSize: 12 }}>
                      {voice.voice ?? <span className="faint">the model names it</span>}
                    </td>
                    <td className="actions">
                      <button className="link" type="button" onClick={() => setEditingVoice({ stored: voice })}>
                        Change
                      </button>
                      <button
                        className="link danger"
                        style={{ marginLeft: 14 }}
                        type="button"
                        onClick={() => setRemovingVoice(voice)}
                      >
                        Remove
                      </button>
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          )}
          {loaded && providers.length > 0 ? (
            <div className="panel-foot" style={{ padding: "12px 18px" }}>
              <button className="btn small" type="button" onClick={() => setEditingVoice({ stored: null })}>
                <Icon name="plus" size={13} strokeWidth={1.8} />
                Add a voice
              </button>
            </div>
          ) : null}
        </div>

        <div className="section-title">Recognisers and language models</div>
        <div className="card table-card">
          {!loaded ? (
            <div className="loading">Loading…</div>
          ) : models.length === 0 ? (
            <Empty title="No recogniser and no language model set up">
              <span>
                A recogniser turns a call's audio into a transcript, and a language model can summarise that transcript.
                Neither does anything until a flow has a <b>Transcribe</b> step in it. One of each is enough: a step names
                no model, it uses the organisation's. A model for drafting call flows is set up here too, and is what
                the flow editor's Copilot tab asks.
              </span>
            </Empty>
          ) : (
            <table className="table">
              <thead>
                <tr>
                  <th>Name</th>
                  <th style={{ width: 160 }}>Does</th>
                  <th style={{ width: 150 }}>Provider</th>
                  <th style={{ width: 170 }}>Model</th>
                  <th style={{ width: 90 }}>Language</th>
                  <th>Sends, to</th>
                  <th />
                </tr>
              </thead>
              <tbody>
                {models.map((model) => (
                  <tr key={model.id}>
                    <td style={{ fontWeight: 500 }}>{model.name}</td>
                    <td>
                      <span className={modelSendsCallContent(model, kinds) ? "pill warn" : "pill idle"}>
                        {capabilityLabel(model.capability)}
                      </span>
                    </td>
                    <td className="muted">{model.provider_name}</td>
                    <td className="mono faint" style={{ fontSize: 12 }}>
                      {model.model}
                    </td>
                    <td className="mono faint" style={{ fontSize: 12 }}>
                      {model.language ?? <span className="faint">provider decides</span>}
                    </td>
                    <td className="faint" style={{ fontSize: 11.5 }}>
                      {model.sends}{" "}
                      <span className="mono" style={{ fontSize: 11 }}>
                        {model.endpoint_url}
                      </span>
                    </td>
                    <td className="actions">
                      <button className="link" type="button" onClick={() => setEditingModel({ stored: model })}>
                        Change
                      </button>
                      <button
                        className="link danger"
                        style={{ marginLeft: 14 }}
                        type="button"
                        onClick={() => setRemovingModel(model)}
                      >
                        Remove
                      </button>
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          )}
          {loaded && providers.length > 0 ? (
            <div className="panel-foot" style={{ padding: "12px 18px" }}>
              <button className="btn small" type="button" onClick={() => setEditingModel({ stored: null })}>
                <Icon name="plus" size={13} strokeWidth={1.8} />
                Add a recogniser, a language model or a drafting model
              </button>
            </div>
          ) : null}
        </div>
      </div>

      {editingProvider ? (
        <ProviderEditor
          stored={editingProvider.stored}
          kinds={kinds}
          onClose={() => setEditingProvider(null)}
          onSaved={() => void load()}
        />
      ) : null}
      {editingVoice ? (
        <VoiceEditor
          stored={editingVoice.stored}
          providers={providers ?? []}
          kinds={kinds}
          onClose={() => setEditingVoice(null)}
          onSaved={() => void load()}
        />
      ) : null}
      {editingModel ? (
        <ModelEditor
          stored={editingModel.stored}
          providers={providers ?? []}
          kinds={kinds}
          onClose={() => setEditingModel(null)}
          onSaved={() => void load()}
        />
      ) : null}
      {removingProvider ? (
        <Confirm
          title={`Remove “${removingProvider.name}”?`}
          message="Its key, its voices and its recognisers and language models are removed with it, and cannot be brought back. Prompts already written keep their audio, and transcripts already made keep their text."
          confirm="Remove"
          onConfirm={() => void removeProvider(removingProvider)}
          onClose={() => setRemovingProvider(null)}
        />
      ) : null}
      {removingModel ? (
        <Confirm
          title={`Remove “${removingModel.name}”?`}
          message={
            removingModel.capability === "flow-copilot"
              ? "Flows already drafted are untouched. The copilot will say there is no model set up for drafting until another is added."
              : "Transcripts already made keep their text. A flow with a Transcribe step in it will report that there is nothing set up to do it with until another is added."
          }
          confirm="Remove"
          onConfirm={() => void removeModel(removingModel)}
          onClose={() => setRemovingModel(null)}
        />
      ) : null}
      {removingVoice ? (
        <Confirm
          title={`Remove “${removingVoice.name}”?`}
          message="Prompts already written with it keep their audio; it just cannot be chosen again."
          confirm="Remove"
          onConfirm={() => void removeVoice(removingVoice)}
          onClose={() => setRemovingVoice(null)}
        />
      ) : null}
    </>
  );
}

/** Add a provider, or change `stored`. The key is typed here and never shown back. */
function ProviderEditor({
  stored,
  kinds,
  onClose,
  onSaved,
}: {
  stored: AiProvider | null;
  kinds: AiProviderKindDescription[];
  onClose: () => void;
  onSaved: () => void;
}) {
  const [form, setForm] = useState<AiProviderForm>(() => (stored ? providerForm(stored) : blankProviderForm(kinds)));
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const update = (changes: Partial<AiProviderForm>) => setForm((current) => ({ ...current, ...changes }));
  const problems = providerProblems(form, stored);
  const readOnly = whyReadOnly(useViewing(), stored?.has_api_key ?? false);
  const url = speechUrl(form, kinds);
  const hosting = HOSTINGS.find((candidate) => candidate.value === form.hosting);
  // The rule the server also holds: a key only travels over TLS, or to a loopback address.
  const keySafe = mayCarryAKey(form.baseUrl);

  const submit = async (event: FormEvent) => {
    event.preventDefault();
    setBusy(true);
    setError(null);
    try {
      const settings = providerSettings(form);
      const saved = stored ? await api.ai.updateProvider(stored.id, settings) : await api.ai.createProvider(settings);
      toast(stored ? `“${saved.name}” saved` : `“${saved.name}” added`);
      onSaved();
      onClose();
    } catch (failure) {
      // A missing master key (409) or a setting the server refuses (422) is said here, and what was
      // typed stays for another try.
      setError(failure instanceof Error ? failure.message : String(failure));
      setBusy(false);
    }
  };

  return (
    <Modal title={stored ? `Change “${stored.name}”` : "Add a provider"} onClose={onClose} width={560}>
      <form className="stack" onSubmit={submit}>
        {readOnly ? (
          <div className="notice warn">
            <Icon name="warning" />
            <span>{readOnly}</span>
          </div>
        ) : null}
        <Field label="Name" hint="Yours, to tell it apart from another provider.">
          <input
            className="input"
            value={form.name}
            onChange={(event) => update({ name: event.target.value })}
            autoFocus
          />
        </Field>
        <div className="grid-2">
          <Field label="Interface" hint="Which provider's interface the endpoint speaks.">
            <select
              className="select"
              value={form.kind}
              onChange={(event) => {
                const kind = event.target.value as AiProviderForm["kind"];
                const offered = kinds.find((candidate) => candidate.kind === kind)?.default_base_url;
                // Moving to another interface offers its own address, unless one has been typed over it.
                const wasDefault = kinds.some((candidate) => candidate.default_base_url === form.baseUrl.trim());
                update({ kind, baseUrl: wasDefault && offered ? offered : form.baseUrl });
              }}
            >
              {PROVIDER_KINDS.filter((candidate) => kinds.some((offered) => offered.kind === candidate.value)).map(
                (candidate) => (
                  <option key={candidate.value} value={candidate.value}>
                    {candidate.label}
                  </option>
                ),
              )}
            </select>
          </Field>
          <Field label="Where it runs" hint={hosting?.hint}>
            <select
              className="select"
              value={form.hosting}
              onChange={(event) => update({ hosting: event.target.value as AiProviderForm["hosting"] })}
            >
              {HOSTINGS.map((candidate) => (
                <option key={candidate.value} value={candidate.value}>
                  {candidate.label}
                </option>
              ))}
            </select>
          </Field>
        </div>
        <Field
          label="Endpoint address"
          hint={
            url ? (
              <>
                A generation will send to <span className="mono">{url}</span>
              </>
            ) : (
              "The address the path is added to, such as https://api.example.com, or http://127.0.0.1:8000 for one on this machine."
            )
          }
        >
          <input
            className="input mono"
            value={form.baseUrl}
            onChange={(event) => update({ baseUrl: event.target.value })}
            spellCheck={false}
          />
        </Field>
        <Field
          label="Key"
          hint={
            stored?.has_api_key
              ? "Leave empty to keep the stored key."
              : keySafe
                ? "Stored sealed, and never shown again. An endpoint on your own hardware may need none."
                : "This address is plain http to a host that is not loopback, so a key cannot be sent to it."
          }
        >
          <input
            className="input"
            type="password"
            value={form.apiKey}
            onChange={(event) => update({ apiKey: event.target.value })}
            autoComplete="new-password"
            disabled={!keySafe && !stored?.has_api_key}
          />
        </Field>
        {error ? (
          <div className="notice crit">
            <Icon name="warning" />
            <span>{error}</span>
          </div>
        ) : null}
        <div className="panel-foot" style={{ marginTop: 4, alignItems: "center" }}>
          <span className="faint" style={{ marginRight: "auto", fontSize: 12.5 }}>
            {problems[0] ?? ""}
          </span>
          <button className="btn" type="button" onClick={onClose}>
            Cancel
          </button>
          <button
            className="btn primary"
            type="submit"
            disabled={busy || problems.length > 0 || readOnly !== null}
            title={readOnly ?? undefined}
          >
            {busy ? "Saving…" : stored ? "Save" : "Add provider"}
          </button>
        </div>
      </form>
    </Modal>
  );
}

/** Add a voice on one of the organisation's providers, or change `stored`. */
function VoiceEditor({
  stored,
  providers,
  kinds,
  onClose,
  onSaved,
}: {
  stored: AiVoice | null;
  providers: AiProvider[];
  kinds: AiProviderKindDescription[];
  onClose: () => void;
  onSaved: () => void;
}) {
  const [form, setForm] = useState<AiVoiceForm>(() => (stored ? voiceForm(stored) : blankVoiceForm(providers)));
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const update = (changes: Partial<AiVoiceForm>) => setForm((current) => ({ ...current, ...changes }));
  const problems = voiceProblems(form, providers, kinds);
  const needsIdentifier = needsAVoiceIdentifier(form, providers, kinds);
  const provider = providers.find((candidate) => candidate.id === form.providerId) ?? null;

  const submit = async (event: FormEvent) => {
    event.preventDefault();
    setBusy(true);
    setError(null);
    try {
      const settings = voiceSettings(form, providers, kinds);
      const saved = stored ? await api.ai.updateVoice(stored.id, settings) : await api.ai.createVoice(settings);
      toast(stored ? `“${saved.name}” saved` : `“${saved.name}” added`);
      onSaved();
      onClose();
    } catch (failure) {
      setError(failure instanceof Error ? failure.message : String(failure));
      setBusy(false);
    }
  };

  return (
    <Modal title={stored ? `Change “${stored.name}”` : "Add a voice"} onClose={onClose} width={560}>
      <form className="stack" onSubmit={submit}>
        <Field label="Name" hint="What you will pick in the prompt editor.">
          <input
            className="input"
            value={form.name}
            onChange={(event) => update({ name: event.target.value })}
            autoFocus
          />
        </Field>
        <Field
          label="Provider"
          hint={provider ? `Text spoken with it goes to ${provider.endpoint_host}.` : undefined}
        >
          <select
            className="select"
            value={form.providerId}
            onChange={(event) => update({ providerId: event.target.value })}
          >
            {providers.map((candidate) => (
              <option key={candidate.id} value={candidate.id}>
                {candidate.name}
              </option>
            ))}
          </select>
        </Field>
        <Field label="Model" hint="The model identifier the provider gives, copied as it is written there.">
          <input
            className="input mono"
            value={form.model}
            onChange={(event) => update({ model: event.target.value })}
            spellCheck={false}
          />
        </Field>
        {needsIdentifier ? (
          <Field label="Voice identifier" hint="The voice's own identifier at the provider, beside the model.">
            <input
              className="input mono"
              value={form.voice}
              onChange={(event) => update({ voice: event.target.value })}
              spellCheck={false}
            />
          </Field>
        ) : (
          <span className="hint">This provider's model names the voice by itself, so there is no identifier to give.</span>
        )}
        {error ? (
          <div className="notice crit">
            <Icon name="warning" />
            <span>{error}</span>
          </div>
        ) : null}
        <div className="panel-foot" style={{ marginTop: 4, alignItems: "center" }}>
          <span className="faint" style={{ marginRight: "auto", fontSize: 12.5 }}>
            {problems[0] ?? ""}
          </span>
          <button className="btn" type="button" onClick={onClose}>
            Cancel
          </button>
          <button className="btn primary" type="submit" disabled={busy || problems.length > 0}>
            {busy ? "Saving…" : stored ? "Save" : "Add voice"}
          </button>
        </div>
      </form>
    </Modal>
  );
}

/** Add a recogniser or a language model on one of the organisation's providers, or change `stored`.
 *
 * The provider list is narrowed to the ones whose kind actually serves what is being set up, so an
 * administrator cannot pick a pairing the server would refuse. What the thing sends is shown from the
 * server's own sentence, beside the address it goes to — for a recogniser that is the callers' voices, and
 * this is the last screen before that becomes possible. */
function ModelEditor({
  stored,
  providers,
  kinds,
  onClose,
  onSaved,
}: {
  stored: AiModel | null;
  providers: AiProvider[];
  kinds: AiProviderKindDescription[];
  onClose: () => void;
  onSaved: () => void;
}) {
  const [form, setForm] = useState<AiModelForm>(() => (stored ? modelForm(stored) : blankModelForm(providers, kinds)));
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const update = (changes: Partial<AiModelForm>) => setForm((current) => ({ ...current, ...changes }));
  const problems = modelProblems(form, providers, kinds);
  const able = providers.filter((provider) => kindServes(provider.kind, form.capability, kinds));
  const provider = providers.find((candidate) => candidate.id === form.providerId) ?? null;
  const url = provider ? capabilityUrl(provider.base_url, provider.kind, form.capability, kinds) : null;
  const sends =
    provider
      ? capabilitiesOf(provider.kind, kinds).find((candidate) => candidate.capability === form.capability)?.sends
      : undefined;

  const submit = async (event: FormEvent) => {
    event.preventDefault();
    setBusy(true);
    setError(null);
    try {
      const settings = modelSettings(form);
      const saved = stored ? await api.ai.updateModel(stored.id, settings) : await api.ai.createModel(settings);
      toast(stored ? `“${saved.name}” saved` : `“${saved.name}” added`);
      onSaved();
      onClose();
    } catch (failure) {
      setError(failure instanceof Error ? failure.message : String(failure));
      setBusy(false);
    }
  };

  return (
    <Modal
      title={stored ? `Change “${stored.name}”` : "Add a recogniser, a language model or a drafting model"}
      onClose={onClose}
      width={560}
    >
      <form className="stack" onSubmit={submit}>
        <Field label="What it does" hint={CAPABILITIES.find((candidate) => candidate.value === form.capability)?.what}>
          <select
            className="select"
            value={form.capability}
            onChange={(event) => {
              const capability = event.target.value as AiCapability;
              // Moving to another capability may leave the chosen provider unable to serve it, so the
              // first one that can is offered instead of a pairing the server would refuse.
              const keeps = providers.some(
                (candidate) => candidate.id === form.providerId && kindServes(candidate.kind, capability, kinds),
              );
              const first = providers.find((candidate) => kindServes(candidate.kind, capability, kinds));
              update({
                capability,
                providerId: keeps ? form.providerId : (first?.id ?? form.providerId),
                language: capability === "speech-to-text" ? form.language : "",
              });
            }}
          >
            {MODEL_CAPABILITIES.map((capability) => (
              <option key={capability} value={capability}>
                {capabilityLabel(capability)}
              </option>
            ))}
          </select>
        </Field>
        <Field label="Name" hint="Yours, to tell it apart from another.">
          <input
            className="input"
            value={form.name}
            onChange={(event) => update({ name: event.target.value })}
            autoFocus
          />
        </Field>
        <Field
          label="Provider"
          hint={
            able.length === 0
              ? `None of your providers does ${capabilityLabel(form.capability).toLowerCase()}. Add one that does.`
              : undefined
          }
        >
          <select
            className="select"
            value={form.providerId}
            onChange={(event) => update({ providerId: event.target.value })}
          >
            {able.map((candidate) => (
              <option key={candidate.id} value={candidate.id}>
                {candidate.name}
              </option>
            ))}
          </select>
        </Field>
        {sends && url ? (
          <div className="notice warn">
            <Icon name="warning" />
            <span>
              Using this sends <b>{sends}</b> to <span className="mono">{url}</span>. {usedWhen(form.capability)}
            </span>
          </div>
        ) : null}
        <Field label="Model" hint="The model identifier the provider gives, copied as it is written there.">
          <input
            className="input mono"
            value={form.model}
            onChange={(event) => update({ model: event.target.value })}
            spellCheck={false}
          />
        </Field>
        {takesALanguage(form.capability) ? (
          <Field
            label="Language"
            hint="The language to expect, as a tag such as nl or en-GB. Leave empty to let the provider decide."
          >
            <input
              className="input mono"
              value={form.language}
              onChange={(event) => update({ language: event.target.value })}
              spellCheck={false}
              placeholder="provider decides"
            />
          </Field>
        ) : (
          <span className="hint">
            A language model takes the transcript in whatever language it is already in, so there is no language to set.
          </span>
        )}
        {error ? (
          <div className="notice crit">
            <Icon name="warning" />
            <span>{error}</span>
          </div>
        ) : null}
        <div className="panel-foot" style={{ marginTop: 4, alignItems: "center" }}>
          <span className="faint" style={{ marginRight: "auto", fontSize: 12.5 }}>
            {problems[0] ?? ""}
          </span>
          <button className="btn" type="button" onClick={onClose}>
            Cancel
          </button>
          <button className="btn primary" type="submit" disabled={busy || problems.length > 0}>
            {busy ? "Saving…" : stored ? "Save" : "Add"}
          </button>
        </div>
      </form>
    </Modal>
  );
}
