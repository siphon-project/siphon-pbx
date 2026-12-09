// Where an organisation keeps its voice bots. A bot is a record with a name of its own, which is what a
// flow's voice block picks it out by; how the bot is reached is an attribute of it, not what it is.
//
// **Two kinds, and neither is the real one.** A bot at an endpoint somebody else runs is what every bot
// was: an address and a secret, and the recognition, the model and the voice are that bot's own business. A
// bot this PBX runs has no address of its own — the deployment's voice runtime is where the media engine
// dials it — and names which of the organisation's own models and voices do the three jobs a conversation
// needs. A flow's voice block cannot tell them apart, and the copy on this page must not suggest one is a
// fallback for the other.
//
// Three things this page has to be honest about, because nothing else in the product is:
//   * what leaves the machine — on a call that reaches a voice block, everything the caller says, and the
//     block's instructions. That is a materially bigger disclosure than a prompt's text, and the host it
//     goes to is shown as a fact read off the address rather than as a setting. For a bot this PBX runs the
//     sentence per job comes from the server (`/voice-runtime`), so no claim about what is sent is written
//     out a second time here;
//   * that none of it is required — an organisation with no bot is the ordinary state, and a flow's voice
//     blocks then take their unavailable output;
//   * that a model the runtime loads itself has run on no host this project has. It is offered because the
//     runtime really does build the pipeline for it and really does refuse it by name where its image
//     carries none; it is labelled as unproven because that is what it is.
//
// The compatibility rule is said here rather than left for a refusal to explain: a voice block that names
// no bot goes to the organisation's bot while there is exactly one to mean, and to none once there are
// several. That is why adding a second bot can be refused while a live flow leaves a block unsaid, and the
// refusal the server sends names the flows.
//
// The bot the operator provides is shown here read-only, by name and nothing else, marked as the operator's:
// a voice block that names no bot reaches it while the organisation has no bot of its own. It is not a row of
// the organisation's list, because nothing on this page can change, remove or name it.

import { type FormEvent, useCallback, useEffect, useState } from "react";
import { api } from "../api/client";
import type {
  AiModel,
  AiVoice,
  AudioSettingDescription,
  ProvidedVoiceBot,
  VoiceBot,
  VoiceBotContextDescription,
  VoiceBotMediaDescription,
  VoiceBotKind,
  VoiceBotRoleName,
  VoiceRuntimeHosting,
} from "../api/types";
import { AudioSettings, type VoiceBotTab, VoiceBotTabs } from "../components/AudioSettings";
import { ContextPicker } from "../components/ContextPicker";
import { PrepareFields } from "../components/PrepareFields";
import { MediaPicker } from "../components/MediaPicker";
import { Field } from "../components/Fields";
import { Icon } from "../components/Icon";
import { Confirm, Modal } from "../components/Modal";
import { Empty, Topbar } from "../components/Page";
import { toast, toastError } from "../components/Toasts";
import { refresh } from "../directory";
import { useViewing, whyReadOnly, whyUnavailable } from "../view";
import {
  blankVoiceBotForm,
  endpointHost,
  recogniserSource,
  type VoiceBotForm,
  voiceBotForm,
  voiceBotProblems,
  voiceBotSettings,
  voiceSource,
} from "../voiceBot";
import { audioProblems, changedCount } from "../voiceBotAudio";

/** What each job of a bot this PBX runs is called on screen. */
const ROLE_LABELS: Record<VoiceBotRoleName, string> = {
  speech_to_text: "Hears the caller",
  language_model: "Decides what to say",
  text_to_speech: "Speaks",
};

export function VoiceBots() {
  const [bots, setBots] = useState<VoiceBot[] | null>(null);
  const [editing, setEditing] = useState<{ stored: VoiceBot | null; kind: VoiceBotKind } | null>(null);
  const [removing, setRemoving] = useState<VoiceBot | null>(null);
  // Whether this deployment runs bots, and what each job of one sends. Null while it is being read, so the
  // page never offers a kind it does not yet know is offerable.
  const [hosting, setHosting] = useState<VoiceRuntimeHosting | null>(null);
  // The organisation's own models and voices, for the pickers. Read once with the bots: a hosted bot names
  // rows that already exist, and an organisation with none is told to set one up rather than shown an empty
  // list with no explanation.
  const [models, setModels] = useState<AiModel[]>([]);
  const [voices, setVoices] = useState<AiVoice[]>([]);
  // The bot the operator provides, if any. Its own read, like the two above: a failure to read it must not
  // stop the organisation's own bots from being shown.
  const [provided, setProvided] = useState<ProvidedVoiceBot | null>(null);

  const load = useCallback(async () => {
    try {
      setBots(await api.voiceBots.list());
    } catch (error) {
      setBots([]);
      toastError(error);
    }
    // Each of these is a separate concern from the list: a deployment that runs no bots, or an organisation
    // with no providers, is a normal state and must not stop the bots from being shown.
    try {
      setHosting(await api.voiceRuntime.get());
    } catch {
      setHosting({ runs_bots: false, plain_ws_on_private_networks: false, roles: [] });
    }
    try {
      setProvided(await api.providedVoiceBot.get());
    } catch {
      setProvided(null);
    }
    try {
      const [theirModels, theirVoices] = await Promise.all([api.ai.models(), api.ai.voices()]);
      setModels(theirModels);
      setVoices(theirVoices);
    } catch {
      setModels([]);
      setVoices([]);
    }
  }, []);

  useEffect(() => {
    void load();
  }, [load]);

  // The flow editor's bot picker reads the directory, so every write here refreshes that part of it as
  // well as this page's own list. Without it a bot added on this page is missing from the picker until
  // something else reloads the directory.
  const saved = async () => {
    await load();
    await refresh("voiceBots");
  };

  const remove = async (bot: VoiceBot) => {
    try {
      await api.voiceBots.remove(bot.id);
      toast(`“${bot.name}” removed`);
      await saved();
    } catch (error) {
      toastError(error);
    }
  };

  const loaded = bots !== null;
  // The operator may let organisations use only the bot it provides. Then nothing here can be added, and the
  // server refuses it anyway (`organisation_bots_not_allowed`): the buttons are hidden rather than offered.
  const operatorOnly = onlyTheOperatorsBot(provided);

  return (
    <>
      <Topbar
        title="Voice bots"
        note={loaded ? `${bots.length} ${bots.length === 1 ? "bot" : "bots"}` : undefined}
        actions={
          operatorOnly ? undefined : (
          <>
            {hosting?.runs_bots ? (
              <button
                className="btn"
                type="button"
                onClick={() => setEditing({ stored: null, kind: "endpoint" })}
              >
                <Icon name="plus" size={14} strokeWidth={1.8} />
                At an endpoint
              </button>
            ) : null}
            <button
              className="btn primary"
              type="button"
              onClick={() =>
                setEditing({ stored: null, kind: hosting?.runs_bots ? "hosted" : "endpoint" })
              }
            >
              <Icon name="plus" size={14} strokeWidth={1.8} />
              {hosting?.runs_bots ? "Add a bot" : "Add a bot"}
            </button>
          </>
          )
        }
      />
      <div className="page stack">
        <div className="notice info">
          <Icon name="bot" />
          <span>
            Nothing here is required. With no bot, a flow&rsquo;s voice blocks take their unavailable output
            and the rest of the flow runs as it always did. With one set up, a call that reaches a voice
            block hands that bot <b>everything the caller says</b> and the block&rsquo;s instructions, and
            nothing else about the call: not their number, not their name.
            <br />
            <br />
            {hosting?.runs_bots ? (
              <>
                There are two kinds and both are ordinary. <b>At an endpoint</b> is a WebSocket somebody else
                serves: you give its address and a secret, and it runs the recognition, the model and the
                voice itself, so no key of yours is sent to it. <b>Run here</b> is one this PBX runs: it has
                no address of its own, and you choose which of your own AI providers hear the caller, decide
                what to say and speak. Those providers get your key for the length of the call and nothing is
                stored anywhere new.
              </>
            ) : (
              <>
                A bot is a name you pick it out by and a WebSocket address the media engine dials. It runs
                the recognition, the model and the voice itself, so no key of yours is sent to it. This
                deployment does not run bots of its own; the voice runtime is an optional part of the stack.
              </>
            )}
            <br />
            <br />
            A voice block says which bot takes the call. A block that says none goes to the one bot there is
            while there is exactly one, and to no bot once there are several — so before adding a second bot,
            publish the flows that leave it unsaid with a bot chosen.
            {provided ? (
              <>
                {" "}
                With no bot of your own, it goes to the bot the operator provides, below.
              </>
            ) : null}
          </span>
        </div>

        {operatorOnly ? (
          <div className="notice info">
            <Icon name="bot" />
            <span>
              Your provider chose the bot below as the only voice bot organisations use. Every voice block
              hands its callers to it, whatever bot the block names, and no bot can be added here.
              {bots && bots.length > 0 ? " The bots listed further down are kept but not used." : null}
            </span>
          </div>
        ) : null}

        {provided ? <ProvidedBot provided={provided} ownBots={bots?.length ?? 0} /> : null}

        <div className="card table-card">
          {!loaded ? (
            <div className="loading">Loading…</div>
          ) : bots.length === 0 ? (
            <Empty title="No voice bots yet">
              <span>
                A bot has a name you pick it out by, and a WebSocket address the media engine dials to reach
                it. A flow&rsquo;s voice block names the bot, so a name that says what it is for — the
                after-hours one, the one that takes orders — is worth more than one that says where it runs.
              </span>
            </Empty>
          ) : (
            <table className="table">
              <thead>
                <tr>
                  <th>Bot</th>
                  <th style={{ width: 300 }}>Reached at</th>
                  <th style={{ width: 150 }}>Caller&rsquo;s audio</th>
                  <th style={{ width: 100 }}>Secret</th>
                  <th />
                </tr>
              </thead>
              <tbody>
                {bots.map((bot) => (
                  <tr key={bot.id}>
                    <td style={{ fontWeight: 500 }}>{bot.name}</td>
                    <td style={{ fontSize: 12 }}>
                      {bot.kind === "hosted" ? (
                        // A bot this PBX runs has no address to show, so what goes here is the thing an
                        // administrator actually wants: which job goes where. A local role says so and
                        // shows no host, because it reaches nothing.
                        <div className="stack" style={{ gap: 2 }}>
                          <span className="faint">Run here, on</span>
                          {bot.roles.map((role) => (
                            <span key={role.role} title={role.sends}>
                              <span className="faint">{ROLE_LABELS[role.role]}: </span>
                              <span className="mono">{role.name}</span>
                              {role.is_local ? (
                                <span className="pill" style={{ marginLeft: 6 }}>
                                  in the runtime
                                </span>
                              ) : (
                                <span className="faint mono"> at {role.endpoint_host}</span>
                              )}
                            </span>
                          ))}
                        </div>
                      ) : (
                        <span className="mono faint">{bot.endpoint_host}</span>
                      )}
                    </td>
                    <td>
                      {/* A bot whose address is neither wss:// nor loopback is refused, so this reads as a
                          fact rather than a warning to act on — and it is still shown, because where a
                          caller's voice goes in the clear is not something to leave unsaid. */}
                      {bot.is_protected ? (
                        <span className="pill ok">protected</span>
                      ) : (
                        <span className="pill crit">in the clear</span>
                      )}
                    </td>
                    <td>
                      {bot.kind === "hosted" ? (
                        // Not "none" as a thing to fix: a bot this PBX runs authenticates as the
                        // deployment's own runtime, which has a token of its own, and the database refuses
                        // to store a secret on it at all.
                        <span className="pill">not needed</span>
                      ) : bot.has_secret ? (
                        <span className="pill ok">set</span>
                      ) : (
                        <span className="pill warn">none</span>
                      )}
                    </td>
                    <td className="actions">
                      <button
                        className="link"
                        type="button"
                        onClick={() => setEditing({ stored: bot, kind: bot.kind })}
                      >
                        Change
                      </button>
                      <button
                        className="link danger"
                        style={{ marginLeft: 14 }}
                        type="button"
                        onClick={() => setRemoving(bot)}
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
      </div>
      {editing ? (
        <BotEditor
          stored={editing.stored}
          kind={editing.kind}
          hosting={hosting}
          models={models}
          voices={voices}
          operatorOnly={operatorOnly}
          onClose={() => setEditing(null)}
          onSaved={() => void saved()}
        />
      ) : null}
      {removing ? (
        <Confirm
          title={`Remove “${removing.name}”?`}
          message="Its secret goes with it and cannot be brought back. A flow that names this bot is refused the removal, and says which flows do; a voice block that names no bot goes to the one bot left, or takes its unavailable output once there is none."
          confirm="Remove"
          onConfirm={() => void remove(removing)}
          onClose={() => setRemoving(null)}
        />
      ) : null}
    </>
  );
}

/** Whether the operator lets this organisation use only the bot it provides, so nothing can be added here. */
export function onlyTheOperatorsBot(provided: ProvidedVoiceBot | null): boolean {
  return provided !== null && !provided.organisations_may_add_bots;
}

/**
 * The bot the operator provides, read-only: its name, and whether a block naming no bot reaches it here.
 * Where it is, and how it proves itself, are the operator's, so neither is shown.
 */
export function ProvidedBot({ provided, ownBots }: { provided: ProvidedVoiceBot; ownBots: number }) {
  return (
    <div className="card table-card">
      <table className="table">
        <thead>
          <tr>
            <th>Provided by the operator</th>
            <th style={{ width: 420 }}>Reached by</th>
          </tr>
        </thead>
        <tbody>
          <tr>
            <td style={{ fontWeight: 500 }}>
              {provided.name}{" "}
              <span className="pill" style={{ marginLeft: 6 }}>
                read only
              </span>
            </td>
            <td style={{ fontSize: 12 }}>
              {!provided.organisations_may_add_bots
                ? "Every voice block of this organisation: the provider chose it as the only bot."
                : ownBots === 0
                  ? "A voice block that names no bot, while this organisation has no bot of its own."
                  : "Nothing here at present: a voice block that names no bot goes to this organisation's own bots first."}
            </td>
          </tr>
        </tbody>
      </table>
    </div>
  );
}

/** Add a bot, or change `stored`. The secret is typed here and never shown back. */
function BotEditor({
  stored,
  kind,
  hosting,
  models,
  voices,
  operatorOnly,
  onClose,
  onSaved,
}: {
  stored: VoiceBot | null;
  kind: VoiceBotKind;
  hosting: VoiceRuntimeHosting | null;
  models: AiModel[];
  voices: AiVoice[];
  /** Whether the operator lets this organisation use only its own bot, which makes the Advanced tab
   *  read-only: the server refuses a change to a bot's audio then (`organisation_bots_not_allowed`). */
  operatorOnly: boolean;
  onClose: () => void;
  onSaved: () => void;
}) {
  // A bot that exists is read back with its roles described but not with their identifiers, so changing one
  // starts from what the list can say and the pickers ask again. Deliberate rather than a gap: a role is
  // what a call is routed through, and re-choosing it is cheaper than a wrong one saved silently.
  const [form, setForm] = useState<VoiceBotForm>(() =>
    stored ? voiceBotForm(stored) : blankVoiceBotForm(kind),
  );
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [contexts, setContexts] = useState<VoiceBotContextDescription[] | null>(null);
  const [media, setMedia] = useState<VoiceBotMediaDescription[] | null>(null);
  const [audioCatalogue, setAudioCatalogue] = useState<AudioSettingDescription[] | null>(null);
  const [tab, setTab] = useState<VoiceBotTab>("general");
  useEffect(() => {
    let active = true;
    api.voiceBots.audio().then(
      (served) => {
        if (active) setAudioCatalogue(served);
      },
      (failure) => toastError(failure),
    );
    api.voiceBots.contexts().then(
      (served) => {
        if (active) setContexts(served);
      },
      (failure) => toastError(failure),
    );
    api.voiceBots.media().then(
      (served) => {
        if (active) setMedia(served);
      },
      (failure) => toastError(failure),
    );
    return () => {
      active = false;
    };
  }, []);
  const update = (changes: Partial<VoiceBotForm>) => setForm((current) => ({ ...current, ...changes }));
  const problems = [
    ...voiceBotProblems(form, stored?.has_secret ?? false, hosting?.plain_ws_on_private_networks ?? false),
    ...(audioCatalogue ? audioProblems(audioCatalogue, form.audio) : []),
  ];
  const viewing = useViewing();
  const readOnly = whyReadOnly(viewing, stored?.has_secret ?? false);
  const host = endpointHost(form.endpoint);
  const languageModels = models.filter((model) => model.capability === "language-model");
  const recognisers = models.filter((model) => model.capability === "speech-to-text");
  const describes = (role: VoiceBotRoleName) => hosting?.roles.find((each) => each.role === role);
  const canBeLocal = (role: VoiceBotRoleName) => describes(role)?.can_be_local ?? false;

  const submit = async (event: FormEvent) => {
    event.preventDefault();
    setBusy(true);
    setError(null);
    try {
      const settings = voiceBotSettings(form);
      const bot = stored ? await api.voiceBots.update(stored.id, settings) : await api.voiceBots.create(settings);
      toast(stored ? `“${bot.name}” saved` : `“${bot.name}” added`);
      onSaved();
      onClose();
    } catch (failure) {
      // A missing master key (409), a name already taken (409), a second bot refused while a live flow
      // leaves a voice block unsaid (409) or a setting the server refuses (422) is said here, and what was
      // typed stays for another try.
      setError(failure instanceof Error ? failure.message : String(failure));
      setBusy(false);
    }
  };

  return (
    <Modal title={stored ? `Change “${stored.name}”` : "Add a bot"} onClose={onClose} width={560}>
      <form className="stack" onSubmit={submit}>
        {readOnly ? (
          <div className="notice warn">
            <Icon name="warning" />
            <span>{readOnly}</span>
          </div>
        ) : null}
        <VoiceBotTabs tab={tab} onTab={setTab} changed={changedCount(form.audio)} />
        {tab === "advanced" ? (
          <AudioSettings
            catalogue={audioCatalogue}
            media={form.media}
            value={form.audio}
            onChange={(audio) => update({ audio })}
            readOnly={
              operatorOnly
                ? "Your provider chose its own bot as the only one organisations use, so a bot's audio settings are kept as they are and cannot be changed here."
                : (readOnly ?? undefined)
            }
          />
        ) : (
          <>
        <Field label="Name" hint="What a flow's voice block picks it out by. Renaming it later changes no flow.">
          <input
            className="input"
            value={form.name}
            onChange={(event) => update({ name: event.target.value })}
            autoFocus
          />
        </Field>
        {/* The kind is chosen only on a new bot. Changing an existing one's kind would throw away either its
            secret or its roles, and doing that behind a radio button is not something to offer: remove the
            bot and add the other kind, which says what is happening. */}
        {stored === null && hosting?.runs_bots ? (
          <Field
            label="How it is reached"
            hint="Neither is a fallback for the other, and a flow's voice block cannot tell them apart."
          >
            <select
              className="select"
              value={form.kind}
              onChange={(event) => update({ kind: event.target.value as VoiceBotKind })}
            >
              <option value="hosted">Run by this PBX, on your own AI providers</option>
              <option value="endpoint">At an endpoint somebody else runs</option>
            </select>
          </Field>
        ) : null}
        {form.kind === "hosted" ? (
          <HostedFields
            form={form}
            update={update}
            hosting={hosting}
            languageModels={languageModels}
            recognisers={recognisers}
            voices={voices}
            canBeLocal={canBeLocal}
          />
        ) : (
          <EndpointFields
            form={form}
            update={update}
            host={host}
            storedHasSecret={stored?.has_secret ?? false}
            plainWsOnPrivateNetworks={hosting?.plain_ws_on_private_networks ?? false}
            prepareClosed={viewing ? whyUnavailable("disclosure") : undefined}
          />
        )}
        {/* Closed to an operator acting as the organisation, as the server closes it: who called and on which
            number is the organisation's to disclose. Shown either way, so the setting is visible to them. */}
        <ContextPicker
          served={contexts}
          value={form.context}
          onChange={(context) => update({ context })}
          closed={viewing ? whyUnavailable("disclosure") : undefined}
        />
        <MediaPicker served={media} value={form.media} onChange={(media) => update({ media })} />
          </>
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
          <button
            className="btn primary"
            type="submit"
            disabled={busy || problems.length > 0 || readOnly !== null}
            title={readOnly ?? undefined}
          >
            {busy ? "Saving…" : stored ? "Save" : "Add bot"}
          </button>
        </div>
      </form>
    </Modal>
  );
}

/** The address and the secret, for a bot somebody else runs. Unchanged by the hosted kind arriving. */
function EndpointFields({
  form,
  update,
  host,
  storedHasSecret,
  plainWsOnPrivateNetworks,
  prepareClosed,
}: {
  form: VoiceBotForm;
  update: (changes: Partial<VoiceBotForm>) => void;
  host: string | null;
  storedHasSecret: boolean;
  plainWsOnPrivateNetworks: boolean;
  /** Why the prepare URL cannot be changed here, which is the same carve-out as the context setting. */
  prepareClosed?: string;
}) {
  return (
    <>
      <Field
          label="Address"
          hint={
            host ? (
              <>
                Everything a caller says on a call that reaches this bot goes to{" "}
                <span className="mono">{host}</span>.
              </>
            ) : plainWsOnPrivateNetworks ? (
              "What the media engine dials. wss://, ws:// to a loopback address, or ws:// to an IP address on a private network this deployment names. Over ws:// a caller's voice and the bot's secret cross that network in clear text."
            ) : (
              "What the media engine dials. wss://, or ws:// only to a loopback address — a caller's voice must not cross a network in clear text."
            )
          }
        >
          <input
            className="input mono"
            placeholder="wss://bot.example.com/stream"
            value={form.endpoint}
            onChange={(event) => update({ endpoint: event.target.value })}
            spellCheck={false}
          />
        </Field>
      <Field
        label={storedHasSecret ? "Replace the secret" : "Secret"}
        hint={
          storedHasSecret
            ? "Stored. It never comes back out, so leave this blank to keep it."
            : "This bot presents it when it reads a call's brief and reports what it made of the conversation. Give the same value to the bot. Each bot has its own, and one bot's secret opens nothing of another's."
        }
      >
        <input
          className="input mono"
          type="password"
          autoComplete="new-password"
          placeholder={storedHasSecret ? "unchanged" : ""}
          value={form.secret}
          onChange={(event) => update({ secret: event.target.value })}
        />
      </Field>
      <PrepareFields
        prepareUrl={form.prepareUrl}
        instanceDomain={form.instanceDomain}
        instanceNetwork={form.instanceNetwork}
        onPrepareUrl={(prepareUrl) => update({ prepareUrl })}
        onInstanceDomain={(instanceDomain) => update({ instanceDomain })}
        onInstanceNetwork={(instanceNetwork) => update({ instanceNetwork })}
        prepareClosed={prepareClosed}
      />
    </>
  );
}

/**
 * The three jobs, for a bot this PBX runs, and what each one sends.
 *
 * **The disclosure is the point of this component, not decoration on it.** A bot sends the caller's own
 * voice, continuously, for as long as the call lasts — which is a different thing to agree to from a prompt's
 * text, and the wording says so because the server wrote it. Each choice shows the sentence for the role and
 * the host it will reach, so an administrator reads what a call will do before they save it.
 */
function HostedFields({
  form,
  update,
  hosting,
  languageModels,
  recognisers,
  voices,
  canBeLocal,
}: {
  form: VoiceBotForm;
  update: (changes: Partial<VoiceBotForm>) => void;
  hosting: VoiceRuntimeHosting | null;
  languageModels: AiModel[];
  recognisers: AiModel[];
  voices: AiVoice[];
  canBeLocal: (role: VoiceBotRoleName) => boolean;
}) {
  const describes = (role: VoiceBotRoleName) => hosting?.roles.find((each) => each.role === role);
  const sends = (role: VoiceBotRoleName, local: boolean) => {
    const description = describes(role);
    return local ? description?.sends_when_local : description?.sends;
  };
  const localRecogniser = recogniserSource(form) === "local";
  const localVoice = voiceSource(form) === "local";
  const providers = new Set(
    [
      ...recognisers.filter((model) => model.id === form.speechToText),
      ...languageModels.filter((model) => model.id === form.languageModel),
    ].map((model) => model.endpoint_host),
  );
  for (const voice of voices) {
    if (voice.id === form.voice) providers.add(voice.endpoint_host);
  }
  const nothingConfigured = languageModels.length === 0;

  return (
    <>
      {nothingConfigured ? (
        <div className="notice warn">
          <Icon name="warning" />
          <span>
            This organisation has no language model set up, so there is nothing for a bot to decide what to
            say with. Add one under <b>AI providers</b> first.
          </span>
        </div>
      ) : null}
      {/* Said once, above the three choices, and naming the hosts the choices resolve to. A caller's voice
          going continuously to a named third party for a whole call is the thing to be plain about. */}
      <div className="notice info">
        <Icon name="warning" />
        <span>
          On every call this bot takes, <b>the caller&rsquo;s voice is sent as audio, continuously, from the
          moment the bot answers until the call ends</b>, and what they said is sent as text on every turn.
          {providers.size > 0 ? (
            <>
              {" "}
              It goes to{" "}
              {[...providers].map((provider, index) => (
                <span key={provider}>
                  {index > 0 ? ", " : ""}
                  <span className="mono">{provider}</span>
                </span>
              ))}
              .
            </>
          ) : null}{" "}
          That is a bigger thing to agree to than writing a prompt, which sends only the words you typed.
        </span>
      </div>
      <Field
        label={ROLE_LABELS.language_model}
        hint={sends("language_model", false) ?? "Which of this organisation's language models decides what to say."}
      >
        <select
          className="select"
          value={form.languageModel}
          onChange={(event) => update({ languageModel: event.target.value })}
        >
          <option value="">Choose a language model…</option>
          {languageModels.map((model) => (
            <option key={model.id} value={model.id}>
              {model.name} — {model.model} at {model.endpoint_host}
            </option>
          ))}
        </select>
      </Field>
      <Field
        label={ROLE_LABELS.speech_to_text}
        hint={sends("speech_to_text", localRecogniser) ?? "What turns the caller's speech into text."}
      >
        <div className="stack" style={{ gap: 6 }}>
          <select
            className="select"
            value={localRecogniser ? "local" : form.speechToText}
            onChange={(event) =>
              event.target.value === "local"
                ? update({ speechToText: "", localSpeechToText: "base" })
                : update({ speechToText: event.target.value, localSpeechToText: "" })
            }
          >
            <option value="">Choose a recogniser…</option>
            {recognisers.map((model) => (
              <option key={model.id} value={model.id}>
                {model.name} — {model.model} at {model.endpoint_host}
              </option>
            ))}
            {canBeLocal("speech_to_text") ? (
              <option value="local">A model the runtime loads itself (not yet proven)</option>
            ) : null}
          </select>
          {localRecogniser ? (
            <LocalModel
              value={form.localSpeechToText}
              placeholder="base"
              onChange={(value) => update({ localSpeechToText: value })}
            />
          ) : null}
        </div>
      </Field>
      <Field
        label={ROLE_LABELS.text_to_speech}
        hint={sends("text_to_speech", localVoice) ?? "What the bot speaks with."}
      >
        <div className="stack" style={{ gap: 6 }}>
          <select
            className="select"
            value={localVoice ? "local" : form.voice}
            onChange={(event) =>
              event.target.value === "local"
                ? update({ voice: "", localVoice: "af_heart" })
                : update({ voice: event.target.value, localVoice: "" })
            }
          >
            <option value="">Choose a voice…</option>
            {voices.map((voice) => (
              <option key={voice.id} value={voice.id}>
                {voice.name} — {voice.model} at {voice.endpoint_host}
              </option>
            ))}
            {canBeLocal("text_to_speech") ? (
              <option value="local">A voice the runtime loads itself (not yet proven)</option>
            ) : null}
          </select>
          {localVoice ? (
            <LocalModel
              value={form.localVoice}
              placeholder="af_heart"
              onChange={(value) => update({ localVoice: value })}
            />
          ) : null}
        </div>
      </Field>
    </>
  );
}

/**
 * The identifier a model inside the runtime is loaded with, and the warning it comes with.
 *
 * **Said plainly because it is true:** these models are built into the runtime's image and the code that
 * loads them is real, and no call on any host this project has ever run through one. A runtime whose image
 * was built without them refuses such a call by name rather than half-serving it, so the failure is loud —
 * but loud is not the same as working, and the label says "not yet proven" rather than implying a choice
 * like any other.
 */
function LocalModel({
  value,
  placeholder,
  onChange,
}: {
  value: string;
  placeholder: string;
  onChange: (value: string) => void;
}) {
  return (
    <>
      <input
        className="input mono"
        placeholder={placeholder}
        value={value}
        onChange={(event) => onChange(event.target.value)}
        spellCheck={false}
      />
      <span className="faint" style={{ fontSize: 12 }}>
        Nothing leaves this machine for this one. It is shipped and configurable and has not yet held a real
        call on any host, and it needs a voice runtime built with the local models and a host that can run
        them &mdash; one built without them refuses the call and says so.
      </span>
    </>
  );
}
