// The receiver every organisation's recorded calls are sent to, and whether an organisation may name its own.
//
// One upload per recorded call, after the call has ended: the call's facts and its audio, signed. The token is
// the receiver's own and goes in write-only. The signing secret is made here, shown once on creation and on
// rotation, and the receiver checks every upload with it. An organisation sees where its calls go and nothing
// of the credentials.

import { type FormEvent, useCallback, useEffect, useState } from "react";
import { api } from "../api/client";
import type { DeploymentRecordingDelivery, SiprecPolicy } from "../api/types";
import { Field, SwitchRow } from "../components/Fields";
import { Icon } from "../components/Icon";
import { Confirm } from "../components/Modal";
import { Topbar } from "../components/Page";
import { SigningSecret } from "../components/SigningSecret";
import { toast, toastError } from "../components/Toasts";
import { receiverProblem } from "../recordingDelivery";

export function RecordingDeliveryPage() {
  const [stored, setStored] = useState<DeploymentRecordingDelivery | undefined>(undefined);
  const [secret, setSecret] = useState<string | null>(null);
  const [removing, setRemoving] = useState(false);

  const load = useCallback(async () => {
    try {
      setStored(await api.operator.recordingDelivery.get());
    } catch (error) {
      toastError(error);
    }
  }, []);

  useEffect(() => {
    void load();
  }, [load]);

  const rotate = async () => {
    try {
      const written = await api.operator.recordingDelivery.rotate();
      setStored(written);
      setSecret(written.signing_secret);
    } catch (error) {
      toastError(error);
    }
  };

  const remove = async () => {
    try {
      await api.operator.recordingDelivery.remove();
      setRemoving(false);
      setSecret(null);
      await load();
      toast("The receiver is removed");
    } catch (error) {
      toastError(error);
    }
  };

  return (
    <>
      <Topbar title="Recording delivery" />
      <div className="page stack">
        {stored === undefined ? (
          <div className="loading">Loading…</div>
        ) : (
          <div className="card panel stack" style={{ maxWidth: 720 }}>
            <div className="panel-head">
              <h2>Where every organisation's recorded calls are sent</h2>
            </div>
            <div className="notice info">
              <Icon name="record" />
              <span>
                {stored.url
                  ? `After a recorded call ends, its facts and its audio are sent to ${stored.url} as one signed upload. A call that recorded nothing sends nothing.`
                  : "None is set, so no recorded call is sent anywhere unless an organisation sets a receiver of its own."}
              </span>
            </div>
            {secret ? <SigningSecret secret={secret} onDismiss={() => setSecret(null)} /> : null}
            <ReceiverForm
              stored={stored}
              onSaved={(written) => {
                setStored(written);
                if (written.signing_secret) setSecret(written.signing_secret);
              }}
            />
            {stored.url ? (
              <div className="panel-foot" style={{ gap: 8 }}>
                <button className="btn" type="button" onClick={() => void rotate()}>
                  Make a new signing secret
                </button>
                <button className="btn danger" type="button" onClick={() => setRemoving(true)}>
                  Remove
                </button>
              </div>
            ) : null}
          </div>
        )}
        <SiprecPolicyCard />
      </div>
      {removing ? (
        <Confirm
          title="Remove the receiver?"
          message="Its token and signing secret go with it. Uploads already queued for an organisation that used it are kept and given up with a reason when they come due; an organisation's own receiver is unaffected."
          confirm="Remove"
          onConfirm={() => void remove()}
          onClose={() => setRemoving(false)}
        />
      ) : null}
    </>
  );
}

function ReceiverForm({
  stored,
  onSaved,
}: {
  stored: DeploymentRecordingDelivery;
  onSaved: (written: DeploymentRecordingDelivery & { signing_secret: string | null }) => void;
}) {
  const [url, setUrl] = useState(stored.url ?? "");
  const [token, setToken] = useState("");
  const [mayOwn, setMayOwn] = useState(stored.organisations_may_set_their_own);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const problem = receiverProblem(url, token, stored.has_token);

  const submit = async (event: FormEvent) => {
    event.preventDefault();
    if (problem) return;
    setBusy(true);
    setError(null);
    try {
      const written = await api.operator.recordingDelivery.set({
        url: url.trim(),
        token: token.trim() === "" ? null : token.trim(),
        organisations_may_set_their_own: mayOwn,
      });
      setToken("");
      onSaved(written);
      toast("Receiver saved");
    } catch (failure) {
      setError(failure instanceof Error ? failure.message : String(failure));
    } finally {
      setBusy(false);
    }
  };

  return (
    <form className="stack" onSubmit={submit}>
      <Field
        label="Address"
        hint="https:// anywhere, or http:// to an address written out inside a private network this deployment names for plain connections (the same setting as a voice bot's). Over http the token and the audio cross that network in clear text."
      >
        <input
          className="input mono"
          type="text"
          value={url}
          placeholder="https://receiver.example.com/recordings"
          onChange={(event) => setUrl(event.target.value)}
        />
      </Field>
      <Field
        label="Token"
        hint={
          stored.has_token
            ? "Stored. Leave blank to keep it; type a new one to replace it. It cannot be read back."
            : "Sent as Authorization: Bearer with every upload. It cannot be read back once saved."
        }
      >
        <input
          className="input mono"
          type="password"
          value={token}
          autoComplete="new-password"
          placeholder={stored.has_token ? "Unchanged" : ""}
          onChange={(event) => setToken(event.target.value)}
        />
      </Field>
      <SwitchRow
        label="Organisations may set a receiver of their own"
        hint="Off makes this the only receiver any organisation uses, and an organisation's own is treated as off."
        on={mayOwn}
        onChange={setMayOwn}
      />
      {error ? <div className="notice danger">{error}</div> : null}
      <div className="panel-foot" style={{ alignItems: "center" }}>
        <span className="faint" style={{ marginRight: "auto", fontSize: 12.5 }}>
          {problem}
        </span>
        <button className="btn primary" type="submit" disabled={busy || problem !== null}>
          {stored.url ? "Save" : "Set up"}
        </button>
      </div>
    </form>
  );
}

/** Whether organisations may switch SIPREC recording on and list its networks themselves. The operator sets an
 *  organisation's on its own page either way. */
function SiprecPolicyCard() {
  const [policy, setPolicy] = useState<SiprecPolicy | null>(null);
  const [busy, setBusy] = useState(false);

  useEffect(() => {
    let active = true;
    api.operator.siprecPolicy.get().then(
      (loaded) => {
        if (active) setPolicy(loaded);
      },
      (error) => {
        if (active) toastError(error);
      },
    );
    return () => {
      active = false;
    };
  }, []);

  const change = async (on: boolean) => {
    setBusy(true);
    try {
      setPolicy(await api.operator.siprecPolicy.set({ organisations_may_manage_their_own: on }));
      toast(on ? "Organisations may manage their own SIPREC recording" : "Only you manage SIPREC recording now");
    } catch (error) {
      toastError(error);
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="card panel stack" style={{ maxWidth: 720 }}>
      <div className="panel-head">
        <h2>Recordings from another PBX (SIPREC)</h2>
      </div>
      <p className="muted" style={{ margin: 0 }}>
        An organisation can take the recording sessions a PBX or SBC sends it (RFC 7866), each kept as a recorded
        call and sent through the receiver above. Switch it on and list the networks it may come from on the
        organisation's own page; a session from anywhere else is refused before it is answered.
      </p>
      {policy ? (
        <SwitchRow
          label="Organisations may manage their own"
          hint="Off leaves it to you: an organisation sees its settings read only. What it set stays in force either way."
          on={policy.organisations_may_manage_their_own}
          onChange={(on) => {
            if (!busy) void change(on);
          }}
        />
      ) : (
        <div className="loading">Loading…</div>
      )}
    </div>
  );
}
