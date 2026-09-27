// Where an organisation configures its own AI providers and the voices on them.
//
// Two things this page has to be honest about, because nothing else in the product is:
//   * what leaves the machine, which today is the prompt text and nothing else;
//   * that none of it is required — a PBX with no provider records and uploads prompts as it always did.
// The notice at the top says both, and each provider shows the host its text would go to, which is a
// fact read off the address rather than a claim.

import { type FormEvent, useCallback, useEffect, useState } from "react";
import { api } from "../api/client";
import type { AiProvider, AiProviderKindDescription, AiVoice } from "../api/types";
import { Field } from "../components/Fields";
import { Icon } from "../components/Icon";
import { Confirm, Modal } from "../components/Modal";
import { Empty, Topbar } from "../components/Page";
import { toast, toastError } from "../components/Toasts";
import {
  type AiProviderForm,
  type AiVoiceForm,
  blankProviderForm,
  blankVoiceForm,
  hostingLabel,
  HOSTINGS,
  kindLabel,
  mayCarryAKey,
  needsAVoiceIdentifier,
  PROVIDER_KINDS,
  providerForm,
  providerProblems,
  providerSettings,
  speechUrl,
  voiceForm,
  voiceProblems,
  voiceSettings,
} from "../aiProviders";

export function AiProviders() {
  const [kinds, setKinds] = useState<AiProviderKindDescription[]>([]);
  const [providers, setProviders] = useState<AiProvider[] | null>(null);
  const [voices, setVoices] = useState<AiVoice[] | null>(null);
  const [editingProvider, setEditingProvider] = useState<{ stored: AiProvider | null } | null>(null);
  const [editingVoice, setEditingVoice] = useState<{ stored: AiVoice | null } | null>(null);
  const [removingProvider, setRemovingProvider] = useState<AiProvider | null>(null);
  const [removingVoice, setRemovingVoice] = useState<AiVoice | null>(null);

  const load = useCallback(async () => {
    try {
      const [foundKinds, foundProviders, foundVoices] = await Promise.all([
        api.ai.kinds(),
        api.ai.providers(),
        api.ai.voices(),
      ]);
      setKinds(foundKinds);
      setProviders(foundProviders);
      setVoices(foundVoices);
    } catch (error) {
      setProviders([]);
      setVoices([]);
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

  const loaded = providers !== null && voices !== null;

  return (
    <>
      <Topbar
        title="AI providers"
        note={loaded ? `${providers.length} configured, ${voices.length} ${voices.length === 1 ? "voice" : "voices"}` : undefined}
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
            Nothing here is required, and a PBX with no provider records and uploads prompts exactly as it always did.
            What a provider is used for today is <b>writing a prompt instead of recording one</b>, and the only thing that
            leaves this machine for it is <b>the text you type</b>. No call audio and no caller information is sent
            anywhere. A prompt that has been written is stored here like any other, so playing it needs no network at all.
          </span>
        </div>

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
                  <th style={{ width: 160 }}>Interface</th>
                  <th style={{ width: 200 }}>Text goes to</th>
                  <th style={{ width: 120 }}>Key</th>
                  <th style={{ width: 80 }}>Voices</th>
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
                      {provider.has_api_key ? (
                        <span className="pill ok">set</span>
                      ) : (
                        <span className="pill idle">none</span>
                      )}
                    </td>
                    <td className="mono muted">{provider.voices}</td>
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
      {removingProvider ? (
        <Confirm
          title={`Remove “${removingProvider.name}”?`}
          message="Its key and its voices are removed with it, and cannot be brought back. Prompts already written keep their audio."
          confirm="Remove"
          onConfirm={() => void removeProvider(removingProvider)}
          onClose={() => setRemovingProvider(null)}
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
          <button className="btn primary" type="submit" disabled={busy || problems.length > 0}>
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
