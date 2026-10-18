// The voice bot the deployment provides for every organisation: what a voice block that names no bot
// reaches, in an organisation that has no bot of its own. An organisation's own bots always come first.
//
// Reached at an endpoint only, with a secret that is required the first time and write-only after: a bot
// this PBX runs names one organisation's own AI providers, and a bot every organisation reaches has no
// organisation whose providers it could name. What an organisation sees of it is its name, nothing else.

import { type FormEvent, useCallback, useEffect, useState } from "react";
import { api } from "../api/client";
import type { DeploymentVoiceBot, DeploymentVoiceBotSettings } from "../api/types";
import { Field } from "../components/Fields";
import { Icon } from "../components/Icon";
import { Confirm } from "../components/Modal";
import { Topbar } from "../components/Page";
import { toast, toastError } from "../components/Toasts";
import { endpointHost } from "../voiceBot";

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
      </div>
      {removing ? (
        <Confirm
          title="Remove the voice bot?"
          message="Its secret goes with it. A voice block that names no bot, in an organisation with no bot of its own, takes its unavailable output from then on."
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
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const host = endpointHost(endpoint);
  const problem = deploymentVoiceBotProblem({ name, endpoint, secret }, stored?.has_secret ?? false);

  const submit = async (event: FormEvent) => {
    event.preventDefault();
    setBusy(true);
    setError(null);
    try {
      const settings: DeploymentVoiceBotSettings = {
        name: name.trim(),
        endpoint: endpoint.trim(),
        secret: secret.trim() === "" ? null : secret.trim(),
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
            "A wss:// address, or ws:// to a loopback address written out for a bot on this machine."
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

/** Why the form cannot be sent yet, or null. The server checks everything again; this only saves a round
 *  trip for the three things it can tell from here. */
export function deploymentVoiceBotProblem(
  form: { name: string; endpoint: string; secret: string },
  storedHasSecret: boolean,
): string | null {
  if (form.name.trim() === "") return "Give it a name.";
  if (endpointHost(form.endpoint) === null) return "Give the address it is reached at.";
  if (!storedHasSecret && form.secret.trim() === "") return "Give it a secret.";
  return null;
}
