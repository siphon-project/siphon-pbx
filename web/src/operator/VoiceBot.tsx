// The voice bot the deployment provides for every organisation: what a voice block that names no bot
// reaches, in an organisation that has no bot of its own. An organisation's own bots always come first.
//
// Reached at an endpoint only, with a secret that is required the first time and write-only after: a bot
// this PBX runs names one organisation's own AI providers, and a bot every organisation reaches has no
// organisation whose providers it could name. What an organisation sees of it is its name, nothing else.

import { type FormEvent, useCallback, useEffect, useState } from "react";
import { api } from "../api/client";
import type {
  AudioSettingDescription,
  DeploymentVoiceBot,
  DeploymentVoiceBotSettings,
  VoiceBotContext,
  VoiceBotContextDescription,
  VoiceBotMedia,
  VoiceBotAudio,
  VoiceBotMediaDescription,
} from "../api/types";
import { AudioSettings, type VoiceBotTab, VoiceBotTabs } from "../components/AudioSettings";
import { ContextPicker } from "../components/ContextPicker";
import { MediaPicker } from "../components/MediaPicker";
import { PrepareFields } from "../components/PrepareFields";
import { Field, SwitchRow } from "../components/Fields";
import { Icon } from "../components/Icon";
import { Confirm } from "../components/Modal";
import { Topbar } from "../components/Page";
import { toast, toastError } from "../components/Toasts";
import { endpointHost, instanceDomainProblem, prepareUrlProblem } from "../voiceBot";
import { audioProblems, changedCount } from "../voiceBotAudio";

export function VoiceBotPage() {
  const [stored, setStored] = useState<DeploymentVoiceBot | null | undefined>(undefined);
  const [removing, setRemoving] = useState(false);

  const load = useCallback(async () => {
    try {
      setStored(await api.operator.voiceBot.get());
    } catch (error) {
      toastError(error);
    }
  }, []);

  useEffect(() => {
    void load();
  }, [load]);

  const remove = async () => {
    try {
      await api.operator.voiceBot.remove();
      setStored(null);
      toast("The voice bot is removed");
    } catch (error) {
      toastError(error);
    }
  };

  return (
    <>
      <Topbar title="Voice bot" />
      <div className="page">
        {stored === undefined ? (
          <div className="loading">Loading…</div>
        ) : (
          <div className="card panel stack" style={{ maxWidth: 720 }}>
            <div className="panel-head">
              <h2>The voice bot every organisation may reach</h2>
            </div>
            <div className="notice info">
              <Icon name="bot" />
              <span>{providedNotice(stored)}</span>
            </div>
            <VoiceBotForm
              stored={stored}
              onSaved={setStored}
              onRemove={stored ? () => setRemoving(true) : null}
            />
          </div>
        )}
        <TransferPolicyCard />
      </div>
      {removing ? (
        <Confirm
          title="Remove the voice bot?"
          message="Its secret goes with it, and so does the setting that starts new organisations with a flow to it. While organisations may not add their own voice bot, removing it is refused. A voice block that names no bot, in an organisation with no bot of its own, takes its unavailable output from then on; the flow new organisations started with then hangs up."
          confirm="Remove"
          onConfirm={() => void remove()}
          onClose={() => setRemoving(false)}
        />
      ) : null}
    </>
  );
}

/** What the page says the bot does, before anything is set up and once it is. */
export function providedNotice(stored: DeploymentVoiceBot | null): string {
  const rule =
    "A voice block that names no bot reaches it while the organisation has no bot of its own; an organisation's own bots always come first, and a block cannot name this one.";
  if (stored === null) {
    return `None is set, so a voice block in an organisation without a bot of its own takes its unavailable output. ${rule}`;
  }
  return `Every caller who reaches it is heard at ${stored.endpoint_host}, whichever organisation they called. ${rule} An organisation sees its name and nothing else.`;
}

function VoiceBotForm({
  stored,
  onSaved,
  onRemove,
}: {
  stored: DeploymentVoiceBot | null;
  onSaved: (bot: DeploymentVoiceBot) => void;
  onRemove: (() => void) | null;
}) {
  const [name, setName] = useState(stored?.name ?? "");
  const [endpoint, setEndpoint] = useState(stored?.endpoint ?? "");
  const [secret, setSecret] = useState("");
  const [startsNewOrganisations, setStartsNewOrganisations] = useState(
    stored?.default_flow_for_new_organisations ?? false,
  );
  const [organisationsMayAddBots, setOrganisationsMayAddBots] = useState(
    stored?.organisations_may_add_bots ?? true,
  );
  const [context, setContext] = useState<VoiceBotContext>(stored?.context ?? "none");
  const [contexts, setContexts] = useState<VoiceBotContextDescription[] | null>(null);
  const [media, setMedia] = useState<VoiceBotMedia>(stored?.media ?? "engine_turns");
  const [mediaServed, setMediaServed] = useState<VoiceBotMediaDescription[] | null>(null);
  const [audio, setAudio] = useState<VoiceBotAudio>(stored?.audio ?? {});
  const [prepareUrl, setPrepareUrl] = useState(stored?.prepare_url ?? "");
  const [instanceDomain, setInstanceDomain] = useState(stored?.instance_domain ?? "");
  const [audioCatalogue, setAudioCatalogue] = useState<AudioSettingDescription[] | null>(null);
  const [tab, setTab] = useState<VoiceBotTab>("general");
  useEffect(() => {
    let active = true;
    api.operator.voiceBot.audio().then(
      (served) => {
        if (active) setAudioCatalogue(served);
      },
      (failure) => toastError(failure),
    );
    api.operator.voiceBot.contexts().then(
      (served) => {
        if (active) setContexts(served);
      },
      (failure) => toastError(failure),
    );
    api.operator.voiceBot.media().then(
      (served) => {
        if (active) setMediaServed(served);
      },
      (failure) => toastError(failure),
    );
    return () => {
      active = false;
    };
  }, []);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const host = endpointHost(endpoint);
  const problem =
    deploymentVoiceBotProblem({ name, endpoint, secret, prepareUrl, instanceDomain }, stored?.has_secret ?? false) ??
    (audioCatalogue ? (audioProblems(audioCatalogue, audio)[0] ?? null) : null);

  const submit = async (event: FormEvent) => {
    event.preventDefault();
    setBusy(true);
    setError(null);
    try {
      const settings: DeploymentVoiceBotSettings = {
        name: name.trim(),
        endpoint: endpoint.trim(),
        secret: secret.trim() === "" ? null : secret.trim(),
        default_flow_for_new_organisations: startsNewOrganisations,
        organisations_may_add_bots: organisationsMayAddBots,
        context,
        media,
        audio,
        // Sent either way: a blank clears a stored one and the same value is no change.
        prepare_url: prepareUrl.trim(),
        instance_domain: instanceDomain.trim(),
      };
      const bot = await api.operator.voiceBot.set(settings);
      setSecret("");
      onSaved(bot);
      toast(`“${bot.name}” saved`);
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
      <VoiceBotTabs tab={tab} onTab={setTab} changed={changedCount(audio)} />
      {tab === "advanced" ? (
        <AudioSettings catalogue={audioCatalogue} media={media} value={audio} onChange={setAudio} />
      ) : (
        <>
      <Field label="Name" hint="What an organisation sees it as. Nothing else about it is shown to them.">
        <input className="input" value={name} onChange={(event) => setName(event.target.value)} />
      </Field>
      <Field
        label="Address"
        hint={
          host ? (
            <>
              Every caller who reaches it goes to <span className="mono">{host}</span>.
            </>
          ) : (
            "A wss:// address, or ws:// to a loopback address written out for a bot on this machine. A bot on a private network of this deployment's may be ws:// to its IP address once that network is named in SIPHON_PBX_VOICE_BOT_PRIVATE_NETWORKS; its secret then crosses that network in clear text."
          )
        }
      >
        <input
          className="input mono"
          value={endpoint}
          placeholder="wss://bot.example.com/stream"
          onChange={(event) => setEndpoint(event.target.value)}
        />
      </Field>
      <Field
        label="Secret"
        hint={
          stored?.has_secret
            ? "Set. Leave empty to keep it; whatever is typed here replaces it and is never shown back."
            : "Required. The bot presents it on every report about a call, on every organisation's calls."
        }
      >
        <input
          className="input mono"
          type="password"
          autoComplete="new-password"
          value={secret}
          onChange={(event) => setSecret(event.target.value)}
        />
      </Field>
      <PrepareFields
        prepareUrl={prepareUrl}
        instanceDomain={instanceDomain}
        onPrepareUrl={setPrepareUrl}
        onInstanceDomain={setInstanceDomain}
      />
      <NewOrganisationsSetting checked={startsNewOrganisations} onChange={setStartsNewOrganisations} />
      <OrganisationBotsSetting checked={organisationsMayAddBots} onChange={setOrganisationsMayAddBots} />
      <ContextPicker
        served={contexts}
        value={context}
        onChange={setContext}
        note="On every organisation's calls, each told its own."
      />
      <MediaPicker served={mediaServed} value={media} onChange={setMedia} />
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
          {problem ?? ""}
        </span>
        {onRemove ? (
          <button className="btn danger" type="button" onClick={onRemove}>
            Remove
          </button>
        ) : null}
        <button className="btn primary" type="submit" disabled={busy || problem !== null}>
          {busy ? "Saving…" : "Save"}
        </button>
      </div>
    </form>
  );
}

/** What the setting does, said beside it: which organisations it affects, and what the flow claims. */
export const NEW_ORGANISATIONS_HINT =
  "An organisation created from now on starts with a published flow, “Every call to the voice bot”, that takes every number of its own no other flow claims and hands the call to this bot. Its administrator can change or replace it like any flow. Organisations that already exist are not touched.";

/** The setting, as a switch with what it does said beside it. */
export function NewOrganisationsSetting({
  checked,
  onChange,
}: {
  checked: boolean;
  onChange: (checked: boolean) => void;
}) {
  return (
    <SwitchRow
      label="New organisations start with a flow that hands every call to this bot"
      hint={NEW_ORGANISATIONS_HINT}
      on={checked}
      onChange={onChange}
    />
  );
}

/** What the any-number policy does, in one sentence. */
export const ANY_NUMBER_HINT =
  "When this is off, no organisation's voice bot may send a caller to a number it names itself: organisations cannot turn it on, and one that had it on is treated as off. Their named transfer destinations are unaffected.";

/** Whether organisations may let a voice bot, any voice bot, send a caller to any number. Saved as it is
 *  switched, for every organisation at once. */
function TransferPolicyCard() {
  const [allowed, setAllowed] = useState<boolean | null>(null);
  useEffect(() => {
    api.operator.transferPolicy.get().then((policy) => setAllowed(policy.organisations_may_allow_any_number), toastError);
  }, []);
  const change = async (on: boolean) => {
    try {
      const saved = await api.operator.transferPolicy.set({ organisations_may_allow_any_number: on });
      setAllowed(saved.organisations_may_allow_any_number);
      toast(on ? "Organisations may allow any number" : "No organisation may allow any number");
    } catch (error) {
      toastError(error);
    }
  };
  return (
    <div className="card panel stack" style={{ maxWidth: 720, marginTop: 16 }}>
      <div className="panel-head">
        <h2>Transfers</h2>
      </div>
      {allowed === null ? (
        <div className="loading">Loading…</div>
      ) : (
        <SwitchRow
          label="Organisations may let a voice bot send a caller to any number"
          hint={ANY_NUMBER_HINT}
          on={allowed}
          onChange={(on) => void change(on)}
        />
      )}
    </div>
  );
}

/** What the setting does, in one sentence. */
export const ORGANISATION_BOTS_HINT =
  "When this is off, this bot is the only one any organisation uses: every voice block reaches it, whatever bot it names, and organisations cannot add their own.";

/** Whether organisations may add voice bots of their own, as a switch with what it does said beside it. */
export function OrganisationBotsSetting({
  checked,
  onChange,
}: {
  checked: boolean;
  onChange: (checked: boolean) => void;
}) {
  return (
    <SwitchRow
      label="Organisations may add their own voice bot"
      hint={ORGANISATION_BOTS_HINT}
      on={checked}
      onChange={onChange}
    />
  );
}

/** Why the form cannot be sent yet, or null. The server checks everything again; this only saves a round
 *  trip for the three things it can tell from here. */
export function deploymentVoiceBotProblem(
  form: { name: string; endpoint: string; secret: string; prepareUrl?: string; instanceDomain?: string },
  storedHasSecret: boolean,
): string | null {
  if (form.name.trim() === "") return "Give it a name.";
  if (endpointHost(form.endpoint) === null) return "Give the address it is reached at.";
  if (!storedHasSecret && form.secret.trim() === "") return "Give it a secret.";
  return prepareUrlProblem(form.prepareUrl ?? "") ?? instanceDomainProblem(form.instanceDomain ?? "");
}
