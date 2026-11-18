// The announcement endpoint the deployment provides for every organisation: what a remote announcement
// block may name beside the organisation's own endpoints, so an operator who runs one announcement service
// for everybody sets it once here.
//
// Every request to it is signed. The signing secret is made by the server when none is supplied, shown once
// (on the first save and on every new secret) and never read back; an operator who manages secrets elsewhere
// may type one, which is write-only too. An organisation sees its name and nothing else.

import { type FormEvent, useCallback, useEffect, useState } from "react";
import { api } from "../api/client";
import type {
  DeploymentAnnouncementEndpoint,
  DeploymentAnnouncementEndpointSettings,
  VoiceBotContext,
  VoiceBotContextDescription,
} from "../api/types";
import { endpointHost } from "../announcementEndpoint";
import { ContextPicker } from "../components/ContextPicker";
import { Field, SwitchRow } from "../components/Fields";
import { Icon } from "../components/Icon";
import { Confirm } from "../components/Modal";
import { Topbar } from "../components/Page";
import { SigningSecret } from "../components/SigningSecret";
import { toast, toastError } from "../components/Toasts";
import { deploymentEndpointProblem, endpointNotice, removeBlockedReason } from "../deploymentAnnouncementEndpoint";

export function AnnouncementEndpointPage() {
  const [stored, setStored] = useState<DeploymentAnnouncementEndpoint | null | undefined>(undefined);
  // The signing secret just made: in memory only, until it is dismissed.
  const [secret, setSecret] = useState<string | null>(null);
  const [removing, setRemoving] = useState(false);
  const [rotating, setRotating] = useState(false);
  // What the server said when it refused a removal, printed as it stands.
  const [removeRefusal, setRemoveRefusal] = useState<string | null>(null);

  const load = useCallback(async () => {
    try {
      setStored(await api.operator.announcementEndpoint.get());
    } catch (error) {
      toastError(error);
    }
  }, []);

  useEffect(() => {
    void load();
  }, [load]);

  const rotate = async () => {
    try {
      const written = await api.operator.announcementEndpoint.rotate();
      setStored(written);
      setSecret(written.signing_secret);
    } catch (error) {
      toastError(error);
    }
  };

  const remove = async () => {
    setRemoveRefusal(null);
    try {
      await api.operator.announcementEndpoint.remove();
      setStored(null);
      setSecret(null);
      toast("The announcement endpoint is removed");
    } catch (failure) {
      // A flow that names it, or the switch being off, is a 409 whose message says which.
      setRemoveRefusal(failure instanceof Error ? failure.message : String(failure));
    }
  };

  return (
    <>
      <Topbar title="Announcement endpoint" />
      <div className="page">
        {stored === undefined ? (
          <div className="loading">Loading…</div>
        ) : (
          <AnnouncementEndpointBody
            stored={stored}
            secret={secret}
            removeRefusal={removeRefusal}
            onDismissSecret={() => setSecret(null)}
            onSaved={(written) => {
              setStored(written);
              if (written.signing_secret) setSecret(written.signing_secret);
              setRemoveRefusal(null);
            }}
            onRotate={() => setRotating(true)}
            onRemove={() => setRemoving(true)}
          />
        )}
      </div>
      {rotating ? (
        <Confirm
          title="Make a new signing secret?"
          message="The new secret is shown once. The endpoint must be given it: until then it rejects every request, because the old secret stops verifying, and a block naming it takes its unavailable output."
          confirm="Make a new secret"
          onConfirm={() => void rotate()}
          onClose={() => setRotating(false)}
        />
      ) : null}
      {removing ? (
        <Confirm
          title="Remove the announcement endpoint?"
          message="Its signing secret goes with it. Removing it is refused while any organisation's flow names it, and while organisations may not add endpoints of their own."
          confirm="Remove"
          onConfirm={() => void remove()}
          onClose={() => setRemoving(false)}
        />
      ) : null}
    </>
  );
}

/** The page's body, with everything it shows passed in, so it can be rendered without the network. */
export function AnnouncementEndpointBody({
  stored,
  secret,
  removeRefusal,
  onDismissSecret,
  onSaved,
  onRotate,
  onRemove,
}: {
  stored: DeploymentAnnouncementEndpoint | null;
  secret: string | null;
  removeRefusal: string | null;
  onDismissSecret: () => void;
  onSaved: (written: DeploymentAnnouncementEndpoint & { signing_secret: string | null }) => void;
  onRotate: () => void;
  onRemove: () => void;
}) {
  return (
    <div className="card panel stack" style={{ maxWidth: 720 }}>
      <div className="panel-head">
        <h2>The announcement endpoint every organisation may use</h2>
      </div>
      <div className="notice info">
        <Icon name="speaker" />
        <span>{endpointNotice(stored)}</span>
      </div>
      {secret ? <SigningSecret secret={secret} what="announcement request" onDismiss={onDismissSecret} /> : null}
      <EndpointForm
        stored={stored}
        removeRefusal={removeRefusal}
        onSaved={onSaved}
        onRotate={onRotate}
        onRemove={onRemove}
      />
    </div>
  );
}

function EndpointForm({
  stored,
  removeRefusal,
  onSaved,
  onRotate,
  onRemove,
}: {
  stored: DeploymentAnnouncementEndpoint | null;
  removeRefusal: string | null;
  onSaved: (written: DeploymentAnnouncementEndpoint & { signing_secret: string | null }) => void;
  onRotate: () => void;
  onRemove: () => void;
}) {
  const [name, setName] = useState(stored?.name ?? "");
  const [url, setUrl] = useState(stored?.url ?? "");
  const [signingSecret, setSigningSecret] = useState("");
  const [context, setContext] = useState<VoiceBotContext>(stored?.context ?? "full");
  const [contexts, setContexts] = useState<VoiceBotContextDescription[] | null>(null);
  const [mayAdd, setMayAdd] = useState(stored?.organisations_may_add_endpoints ?? true);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let active = true;
    // The catalogue a voice bot reads: one setting, one sentence for it, written in one place.
    api.operator.voiceBot.contexts().then(
      (served) => {
        if (active) setContexts(served);
      },
      (failure) => toastError(failure),
    );
    return () => {
      active = false;
    };
  }, []);

  const host = endpointHost(url);
  const problem = deploymentEndpointProblem({ name, url, signingSecret });
  const blocked = stored ? removeBlockedReason(stored) : null;

  const submit = async (event: FormEvent) => {
    event.preventDefault();
    setBusy(true);
    setError(null);
    try {
      const settings: DeploymentAnnouncementEndpointSettings = {
        name: name.trim(),
        url: url.trim(),
        signing_secret: signingSecret.trim() === "" ? null : signingSecret.trim(),
        context,
        organisations_may_add_endpoints: mayAdd,
      };
      const written = await api.operator.announcementEndpoint.set(settings);
      setSigningSecret("");
      onSaved(written);
      toast(`“${written.name}” saved`);
    } catch (failure) {
      // An address the policy refuses (422) or a missing master key (409) is said here, and what was typed
      // stays for another try.
      setError(failure instanceof Error ? failure.message : String(failure));
    } finally {
      setBusy(false);
    }
  };

  return (
    <form className="stack" onSubmit={submit}>
      <Field label="Name" hint="What an organisation's designer shows it as. Nothing else about it is shown to them.">
        <input className="input" value={name} onChange={(event) => setName(event.target.value)} />
      </Field>
      <Field
        label="Address"
        hint={
          host ? (
            <>
              Every call that reaches a block naming it asks <span className="mono">{host}</span> for its audio.
            </>
          ) : (
            "Where the audio is asked for. https only, with no user name or password in it."
          )
        }
      >
        <input
          className="input mono"
          value={url}
          placeholder="https://announcements.example.com/audio"
          spellCheck={false}
          onChange={(event) => setUrl(event.target.value)}
        />
      </Field>
      <Field
        label="Signing secret"
        hint={
          stored
            ? "Set. Leave empty to keep it; whatever is typed here replaces it and is never shown back. Use New secret to have one made."
            : "Optional. Leave empty and one is made and shown once; or supply your own, at least 32 characters, which is never shown back."
        }
      >
        <input
          className="input mono"
          type="password"
          autoComplete="new-password"
          value={signingSecret}
          onChange={(event) => setSigningSecret(event.target.value)}
        />
      </Field>
      <ContextPicker
        served={contexts}
        value={context}
        onChange={setContext}
        note="On every organisation's calls, each told its own."
      />
      <SwitchRow
        label="Organisations may add announcement endpoints of their own"
        hint="When this is off, an organisation cannot add an endpoint or move one it has; the ones it already has keep working, and this endpoint cannot be removed."
        on={mayAdd}
        onChange={setMayAdd}
      />
      {error ? (
        <div className="notice crit">
          <Icon name="warning" />
          <span>{error}</span>
        </div>
      ) : null}
      {removeRefusal ? (
        <div className="notice crit">
          <Icon name="warning" />
          <span>{removeRefusal}</span>
        </div>
      ) : null}
      {blocked ? <span className="faint" style={{ fontSize: 12.5 }}>{blocked}</span> : null}
      <div className="panel-foot" style={{ marginTop: 4, alignItems: "center" }}>
        <span className="faint" style={{ marginRight: "auto", fontSize: 12.5 }}>
          {problem ?? ""}
        </span>
        {stored ? (
          <>
            <button className="btn" type="button" onClick={onRotate}>
              New secret
            </button>
            <button className="btn danger" type="button" onClick={onRemove} disabled={blocked !== null} title={blocked ?? undefined}>
              Remove
            </button>
          </>
        ) : null}
        <button className="btn primary" type="submit" disabled={busy || problem !== null}>
          {busy ? "Saving…" : "Save"}
        </button>
      </div>
    </form>
  );
}
