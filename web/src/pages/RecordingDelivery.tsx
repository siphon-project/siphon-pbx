// Recording delivery: where the organisation's recorded calls are sent, and the uploads waiting or done.
//
// After a recorded call ends and its audio is stored, one signed upload carries the call's facts and its
// audio to the receiver. A call that recorded nothing sends nothing. The token is the receiver's own and
// write-only; the signing secret is made here and shown once, on creation and on rotation. An upload that
// keeps failing is kept as "Given up" with its reason, and can be sent again while its audio is kept.

import { type FormEvent, useCallback, useEffect, useState } from "react";

import { api } from "../api/client";
import type {
  RecordingDeliveryRead,
  RecordingUpload,
  RecordingUploadState,
  SiprecView,
} from "../api/types";
import { Field, SwitchRow } from "../components/Fields";
import { Icon } from "../components/Icon";
import { Confirm } from "../components/Modal";
import { Empty, Topbar } from "../components/Page";
import { SigningSecret } from "../components/SigningSecret";
import { SiprecCard } from "../components/SiprecCard";
import { toast, toastError } from "../components/Toasts";
import { ago } from "../format";
import {
  UPLOAD_FILTERS,
  canResend,
  receiverProblem,
  stateLabel,
  whyNotResent,
} from "../recordingDelivery";
import { Link } from "../router";

export function RecordingDelivery() {
  const [read, setRead] = useState<RecordingDeliveryRead | null>(null);
  const [secret, setSecret] = useState<string | null>(null);
  const [removing, setRemoving] = useState(false);

  const load = useCallback(async () => {
    try {
      setRead(await api.recordingDelivery.get());
    } catch (error) {
      toastError(error);
    }
  }, []);

  useEffect(() => {
    void load();
  }, [load]);

  const rotate = async () => {
    try {
      const written = await api.recordingDelivery.rotate();
      setRead(written);
      setSecret(written.signing_secret);
    } catch (error) {
      toastError(error);
    }
  };

  const remove = async () => {
    try {
      await api.recordingDelivery.remove();
      setRemoving(false);
      setSecret(null);
      await load();
      toast("Receiver removed");
    } catch (error) {
      toastError(error);
    }
  };

  const own = read?.own ?? null;
  return (
    <>
      <Topbar
        title="Recording delivery"
        note={read ? (read.url ?? "Nowhere") : undefined}
        actions={
          own ? (
            <button className="btn danger" type="button" onClick={() => setRemoving(true)}>
              Remove
            </button>
          ) : undefined
        }
      />
      <div className="page stack">
        <div className="card panel stack" style={{ maxWidth: 760 }}>
          <div className="notice info">
            <Icon name="record" />
            <span>{inUse(read)}</span>
          </div>
          {read && !read.organisations_may_set_their_own ? (
            <div className="notice warn">
              <Icon name="warning" />
              <span>
                The operator does not let organisations set a receiver of their own, so the one above is
                used and this form is closed.
              </span>
            </div>
          ) : null}
          {secret ? <SigningSecret secret={secret} onDismiss={() => setSecret(null)} /> : null}
          {read?.organisations_may_set_their_own ? (
            <OwnForm
              key={own?.url ?? "none"}
              own={read.own}
              onSaved={(written) => {
                setRead(written);
                if (written.signing_secret) setSecret(written.signing_secret);
              }}
            />
          ) : null}
          {own ? (
            <div className="panel-foot">
              <button className="btn" type="button" onClick={() => void rotate()}>
                Make a new signing secret
              </button>
            </div>
          ) : null}
        </div>
        <Uploads />
        <OwnSiprec />
        <span className="hint" style={{ maxWidth: 760 }}>
          Only a call a flow <Link to="/flows">recorded</Link>, or a SIPREC session another PBX sent, is sent. The receiver gets one upload per call:
          the call's facts as JSON, then every part of its audio, with an{" "}
          <span className="mono">Authorization: Bearer</span> token and an{" "}
          <span className="mono">X-Siphon-Signature</span> it checks with the signing secret.
        </span>
      </div>
      {removing ? (
        <Confirm
          title="Remove your receiver?"
          confirm="Remove"
          onClose={() => setRemoving(false)}
          onConfirm={() => void remove()}
          message="Its token and signing secret go with it. The operator's receiver, if there is one, is used from then on. Uploads already queued are kept."
        />
      ) : null}
    </>
  );
}

function inUse(read: RecordingDeliveryRead | null): string {
  if (!read) return "Reading where recorded calls go…";
  switch (read.in_use) {
    case "organisation":
      return `Recorded calls are sent to your receiver, ${read.url}.`;
    case "deployment":
      return `Recorded calls are sent to the operator's receiver, ${read.url}.`;
    case "none":
      return "No receiver is set, so no recorded call is sent anywhere.";
  }
}

function OwnForm({
  own,
  onSaved,
}: {
  own: RecordingDeliveryRead["own"];
  onSaved: (written: RecordingDeliveryRead & { signing_secret: string | null }) => void;
}) {
  const [url, setUrl] = useState(own?.url ?? "");
  const [token, setToken] = useState("");
  const [enabled, setEnabled] = useState(own?.enabled ?? true);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const problem = receiverProblem(url, token, own?.has_token ?? false);

  const submit = async (event: FormEvent) => {
    event.preventDefault();
    if (problem) return;
    setBusy(true);
    setError(null);
    try {
      const written = await api.recordingDelivery.set({
        url: url.trim(),
        token: token.trim() === "" ? null : token.trim(),
        enabled,
      });
      setToken("");
      onSaved(written);
      toast(own ? "Receiver saved" : "Receiver set up");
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
        hint="Where each upload is sent. https:// anywhere, or http:// only inside a private network the operator named for plain connections."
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
          own?.has_token
            ? "Stored. Leave blank to keep it; type a new one to replace it. It cannot be read back."
            : "Sent as Authorization: Bearer with every upload. It cannot be read back once saved."
        }
      >
        <input
          className="input mono"
          type="password"
          value={token}
          autoComplete="new-password"
          placeholder={own?.has_token ? "Unchanged" : ""}
          onChange={(event) => setToken(event.target.value)}
        />
      </Field>
      <SwitchRow
        label="Use this receiver"
        hint="Off keeps it written down and sends to the operator's receiver instead."
        on={enabled}
        onChange={setEnabled}
      />
      {error ? <div className="notice danger">{error}</div> : null}
      <div className="panel-foot" style={{ alignItems: "center" }}>
        <span className="faint" style={{ marginRight: "auto", fontSize: 12.5 }}>
          {problem}
        </span>
        <button className="btn primary" type="submit" disabled={busy || problem !== null}>
          {own ? "Save" : "Set up"}
        </button>
      </div>
    </form>
  );
}

function Uploads() {
  const [filter, setFilter] = useState<RecordingUploadState | "">("");
  const [uploads, setUploads] = useState<RecordingUpload[] | null>(null);
  const [resending, setResending] = useState<RecordingUpload | null>(null);

  const load = useCallback(async () => {
    try {
      setUploads(await api.recordingDelivery.uploads(filter === "" ? undefined : filter));
    } catch (error) {
      setUploads([]);
      toastError(error);
    }
  }, [filter]);

  useEffect(() => {
    setUploads(null);
    void load();
  }, [load]);

  const resend = async (upload: RecordingUpload) => {
    try {
      await api.recordingDelivery.resend(upload.call_id);
      setResending(null);
      toast("It will be sent again");
      await load();
    } catch (error) {
      setResending(null);
      toastError(error);
    }
  };

  return (
    <div className="card panel stack" style={{ maxWidth: 760 }}>
      <div className="panel-head">
        <h2>Uploads</h2>
        <div className="seg">
          {UPLOAD_FILTERS.map((option) => (
            <button
              key={option.value}
              type="button"
              className={filter === option.value ? "on" : ""}
              onClick={() => setFilter(option.value)}
            >
              {option.label}
            </button>
          ))}
        </div>
      </div>
      {uploads === null ? (
        <div className="loading">Loading…</div>
      ) : uploads.length === 0 ? (
        <Empty title="No uploads">A recorded call appears here once it has ended.</Empty>
      ) : (
        <table className="table">
          <thead>
            <tr>
              <th>Call</th>
              <th>State</th>
              <th>Tries</th>
              <th />
            </tr>
          </thead>
          <tbody>
            {uploads.map((upload) => (
              <tr key={upload.call_id}>
                <td>
                  <Link to={`/calls?${new URLSearchParams({ call_id: upload.sip_call_id, open: upload.call_id }).toString()}`}>
                    {ago(upload.call_started_at)}
                  </Link>
                </td>
                <td>
                  <div className="stack-tight">
                    <span>{stateLabel(upload.state)}</span>
                    {upload.last_error ? (
                      <span className="faint" style={{ fontSize: 12.5 }}>
                        {upload.last_error}
                      </span>
                    ) : null}
                  </div>
                </td>
                <td className="mono">{upload.attempts}</td>
                <td>
                  <button
                    className="btn"
                    type="button"
                    disabled={!canResend(upload)}
                    title={whyNotResent(upload) ?? undefined}
                    onClick={() => setResending(upload)}
                  >
                    Resend
                  </button>
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      )}
      {resending ? (
        <Confirm
          title="Send this call again?"
          confirm="Resend"
          onClose={() => setResending(null)}
          onConfirm={() => void resend(resending)}
          message="Its facts and audio go to the receiver once more, from the start, with the attempts counted afresh."
        />
      ) : null}
    </div>
  );
}

/** The organisation's SIPREC settings: editable while the operator lets organisations manage their own. */
function OwnSiprec() {
  const [view, setView] = useState<SiprecView | null>(null);

  useEffect(() => {
    let active = true;
    api.siprec.get().then(
      (loaded) => {
        if (active) setView(loaded);
      },
      (error) => {
        if (active) toastError(error);
      },
    );
    return () => {
      active = false;
    };
  }, []);

  return (
    <div style={{ maxWidth: 760 }}>
      <SiprecCard
        view={view}
        editable={view?.organisations_may_manage_their_own ?? false}
        readOnlyNote="The operator sets this for the organisation. Ask them to change it."
        onSave={async (settings) => {
          const written = await api.siprec.set(settings);
          setView(written);
          return written;
        }}
      />
    </div>
  );
}
