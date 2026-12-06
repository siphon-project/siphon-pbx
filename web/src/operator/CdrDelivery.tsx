// The receiver every organisation's call detail records are sent to, and whether an organisation may name its
// own; the deliveries of every receiver, with a resend; and a "resend from" that queues a range again for a
// receiver that was down.
//
// One request per record and receiver, signed, with retries. The operator's receiver gets **every**
// organisation's records, and an organisation's own gets that organisation's as well. The token is the
// receiver's own and goes in write-only; the signing secret is made here, shown once on creation and on
// rotation.

import { type FormEvent, useCallback, useEffect, useState } from "react";

import { api } from "../api/client";
import type {
  CdrDelivery,
  CdrDeliveryState,
  CdrReceiver,
  DeploymentCdrDelivery,
  OrganisationRecord,
} from "../api/types";
import {
  DELIVERY_FILTERS,
  DELIVERY_PAGE,
  nextDeliveryPage,
  receiverLabel,
  resendFromBody,
  resendFromProblem,
} from "../cdrs";
import { Field, SwitchRow } from "../components/Fields";
import { Icon } from "../components/Icon";
import { Confirm } from "../components/Modal";
import { Empty, Topbar } from "../components/Page";
import { SigningSecret } from "../components/SigningSecret";
import { toast, toastError } from "../components/Toasts";
import { receiverProblem } from "../recordingDelivery";
import { DeliveryTable } from "../pages/CdrDelivery";

export function CdrDeliveryPage() {
  const [stored, setStored] = useState<DeploymentCdrDelivery | undefined>(undefined);
  const [secret, setSecret] = useState<string | null>(null);
  const [removing, setRemoving] = useState(false);

  const load = useCallback(async () => {
    try {
      setStored(await api.operator.cdrDelivery.get());
    } catch (error) {
      toastError(error);
    }
  }, []);

  useEffect(() => {
    void load();
  }, [load]);

  const rotate = async () => {
    try {
      const written = await api.operator.cdrDelivery.rotate();
      setStored(written);
      setSecret(written.signing_secret);
    } catch (error) {
      toastError(error);
    }
  };

  const remove = async () => {
    try {
      await api.operator.cdrDelivery.remove();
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
      <Topbar title="CDR delivery" />
      <div className="page stack">
        {stored === undefined ? (
          <div className="loading">Loading…</div>
        ) : (
          <div className="card panel stack" style={{ maxWidth: 720 }}>
            <div className="panel-head">
              <h2>Where every organisation's call records are sent</h2>
            </div>
            <div className="notice info">
              <Icon name="transcript" />
              <span>
                {stored.url
                  ? `After a call ends, its record is sent to ${stored.url} as one signed request. This receiver gets every organisation's records, an organisation's own receiver gets its own as well.`
                  : "None is set, so nothing is sent to the operator. Records are still kept, can be pulled by cursor, and go to any receiver an organisation sets itself."}
              </span>
            </div>
            {secret ? <SigningSecret secret={secret} onDismiss={() => setSecret(null)} what="record" /> : null}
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
        <ResendFrom />
        <OperatorDeliveries />
      </div>
      {removing ? (
        <Confirm
          title="Remove the receiver?"
          message="Its token and signing secret go with it. Deliveries already queued for it are kept and given up with a reason when they come due; an organisation's own receiver is unaffected."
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
  stored: DeploymentCdrDelivery;
  onSaved: (written: DeploymentCdrDelivery & { signing_secret: string | null }) => void;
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
      const written = await api.operator.cdrDelivery.set({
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
        hint="https:// anywhere, or http:// to an address written out inside a private network this deployment names for plain connections (the same setting as a voice bot's). Over http the token and the records cross that network in clear text."
      >
        <input
          className="input mono"
          type="text"
          value={url}
          placeholder="https://receiver.example.com/cdrs"
          onChange={(event) => setUrl(event.target.value)}
        />
      </Field>
      <Field
        label="Token"
        hint={
          stored.has_token
            ? "Stored. Leave blank to keep it; type a new one to replace it. It cannot be read back."
            : "Sent as Authorization: Bearer with every record. It cannot be read back once saved."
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
        hint="Off leaves this the only receiver, and an organisation's own is treated as off. Its records are still sent to this one."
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

/** Queue the records from a time on for a receiver again, for one that was down or lost them. A delivery
 *  already queued is left alone, one delivered or given up goes back to queued, and a record that never had
 *  a delivery for the receiver (frozen before it was set) is queued. */
function ResendFrom() {
  const [receiver, setReceiver] = useState<CdrReceiver>("deployment");
  const [since, setSince] = useState("");
  const [confirming, setConfirming] = useState(false);
  const [busy, setBusy] = useState(false);
  const problem = resendFromProblem(since);

  const send = async () => {
    setBusy(true);
    try {
      const { queued } = await api.operator.cdrDelivery.resendFrom(resendFromBody(receiver, since));
      toast(queued === 1 ? "1 delivery queued" : `${queued} deliveries queued`);
    } catch (error) {
      toastError(error);
    } finally {
      setBusy(false);
      setConfirming(false);
    }
  };

  return (
    <div className="card panel stack" style={{ maxWidth: 720 }}>
      <div className="panel-head">
        <h2>Send records again</h2>
      </div>
      <p className="muted" style={{ margin: 0 }}>
        For a receiver that was down: queue every record that ended at or after a time for it again. Records
        already queued are left alone.
      </p>
      <div className="row" style={{ gap: 8, flexWrap: "wrap", alignItems: "flex-end" }}>
        <Field label="Receiver">
          <select
            className="select"
            value={receiver}
            onChange={(event) => setReceiver(event.target.value as CdrReceiver)}
          >
            <option value="deployment">{receiverLabel("deployment")}</option>
            <option value="organisation">{receiverLabel("organisation")}</option>
          </select>
        </Field>
        <Field label="Ended at or after" hint="In your time zone.">
          <input className="input" type="datetime-local" value={since} onChange={(event) => setSince(event.target.value)} />
        </Field>
        <button className="btn" type="button" disabled={busy || problem !== null} title={problem ?? undefined} onClick={() => setConfirming(true)}>
          Queue them again
        </button>
      </div>
      {confirming ? (
        <Confirm
          title="Send these records again?"
          confirm="Queue"
          onClose={() => setConfirming(false)}
          onConfirm={() => void send()}
          message={`Every record that ended at or after ${since} is queued again for the ${receiverLabel(receiver).toLowerCase()}. It will see records it already has: it dedupes on cdr_id.`}
        />
      ) : null}
    </div>
  );
}

/** Every receiver's deliveries, newest first, narrowed by organisation (the API's own filter) and state. */
function OperatorDeliveries() {
  const [filter, setFilter] = useState<CdrDeliveryState | "">("");
  const [organisation, setOrganisation] = useState("");
  const [organisations, setOrganisations] = useState<OrganisationRecord[]>([]);
  const [deliveries, setDeliveries] = useState<CdrDelivery[] | null>(null);
  const [more, setMore] = useState<number | undefined>(undefined);
  const [resending, setResending] = useState<CdrDelivery | null>(null);

  useEffect(() => {
    let active = true;
    api.operator.organisations.list().then(
      (loaded) => {
        if (active) setOrganisations(loaded);
      },
      (error) => {
        if (active) toastError(error);
      },
    );
    return () => {
      active = false;
    };
  }, []);

  const query = useCallback(
    (before?: number) => ({
      state: filter === "" ? undefined : filter,
      organisation: organisation === "" ? undefined : organisation,
      limit: DELIVERY_PAGE,
      before,
    }),
    [filter, organisation],
  );

  const load = useCallback(async () => {
    try {
      const page = await api.operator.cdrDelivery.deliveries(query());
      setDeliveries(page);
      setMore(nextDeliveryPage(page));
    } catch (error) {
      setDeliveries([]);
      toastError(error);
    }
  }, [query]);

  useEffect(() => {
    setDeliveries(null);
    void load();
  }, [load]);

  const older = async () => {
    try {
      const page = await api.operator.cdrDelivery.deliveries(query(more));
      setDeliveries((shown) => [...(shown ?? []), ...page]);
      setMore(nextDeliveryPage(page));
    } catch (error) {
      toastError(error);
    }
  };

  const resend = async (delivery: CdrDelivery) => {
    try {
      await api.operator.cdrDelivery.resend(delivery.id);
      setResending(null);
      toast("It will be sent again");
      await load();
    } catch (error) {
      setResending(null);
      toastError(error);
    }
  };

  return (
    <div className="card panel stack">
      <div className="panel-head">
        <h2>Deliveries</h2>
        <div className="row" style={{ gap: 8 }}>
          <select
            className="select"
            value={organisation}
            aria-label="Organisation"
            onChange={(event) => setOrganisation(event.target.value)}
          >
            <option value="">Every organisation</option>
            {organisations.map((candidate) => (
              <option key={candidate.id} value={candidate.id}>
                {candidate.name}
              </option>
            ))}
          </select>
          <div className="seg">
            {DELIVERY_FILTERS.map((option) => (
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
      </div>
      {deliveries === null ? (
        <div className="loading">Loading…</div>
      ) : deliveries.length === 0 ? (
        <Empty title="No deliveries">A record appears here once a receiver has been sent one.</Empty>
      ) : (
        <>
          <DeliveryTable deliveries={deliveries} onResend={setResending} operator />
          {more !== undefined ? (
            <div className="row">
              <button className="btn" type="button" onClick={() => void older()}>
                Show older deliveries
              </button>
            </div>
          ) : null}
        </>
      )}
      {resending ? (
        <Confirm
          title="Send this record again?"
          confirm="Resend"
          onClose={() => setResending(null)}
          onConfirm={() => void resend(resending)}
          message="The record goes to its receiver once more, from the start, with the attempts counted afresh."
        />
      ) : null}
    </div>
  );
}
