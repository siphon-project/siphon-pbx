// CDR delivery: where the organisation's call detail records are sent, and the deliveries waiting or done.
//
// A record is made a few seconds after a call ends. One signed JSON request carries it to the receiver, with
// retries, and every record is sent: answered or not. The token is the receiver's own and write-only; the
// signing secret is made here and shown once, on creation and on rotation. A delivery that keeps failing is
// kept as "Given up" with its reason and can be sent again. The operator's own receiver, if there is one, gets
// this organisation's records too.

import { type FormEvent, useCallback, useEffect, useState } from "react";

import { api } from "../api/client";
import type { CdrDelivery as Delivery, CdrDeliveryRead, CdrDeliveryState } from "../api/types";
import { DELIVERY_FILTERS, DELIVERY_PAGE, canResendDelivery, deliveryStateLabel, deliveryTone, nextDeliveryPage, whyNotResentDelivery } from "../cdrs";
import { Field, SwitchRow } from "../components/Fields";
import { Icon } from "../components/Icon";
import { Confirm } from "../components/Modal";
import { Empty, Topbar } from "../components/Page";
import { SigningSecret } from "../components/SigningSecret";
import { toast, toastError } from "../components/Toasts";
import { ago } from "../format";
import { receiverProblem } from "../recordingDelivery";
import { Link } from "../router";

export function CdrDelivery() {
  const [read, setRead] = useState<CdrDeliveryRead | null>(null);
  const [secret, setSecret] = useState<string | null>(null);
  const [removing, setRemoving] = useState(false);

  const load = useCallback(async () => {
    try {
      setRead(await api.cdrDelivery.get());
    } catch (error) {
      toastError(error);
    }
  }, []);

  useEffect(() => {
    void load();
  }, [load]);

  const rotate = async () => {
    try {
      const written = await api.cdrDelivery.rotate();
      setRead(written);
      setSecret(written.signing_secret);
    } catch (error) {
      toastError(error);
    }
  };

  const remove = async () => {
    try {
      await api.cdrDelivery.remove();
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
        title="CDR delivery"
        note={read ? (own ? own.url : "No receiver of your own") : undefined}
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
            <Icon name="transcript" />
            <span>{inUse(read)}</span>
          </div>
          {read && !read.organisations_may_set_their_own ? (
            <div className="notice warn">
              <Icon name="warning" />
              <span>The operator does not let organisations set a receiver of their own, so this form is closed.</span>
            </div>
          ) : null}
          {secret ? <SigningSecret secret={secret} onDismiss={() => setSecret(null)} what="record" /> : null}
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
        <Deliveries />
        <span className="hint" style={{ maxWidth: 760 }}>
          Every call gets one record, a few seconds after it ends. The receiver gets it as JSON with an{" "}
          <span className="mono">Authorization: Bearer</span> token and an{" "}
          <span className="mono">X-Siphon-Signature</span> it checks with the signing secret, and answers 2xx once
          it has the record. Deliveries are at least once: dedupe on <span className="mono">cdr_id</span>. The
          same records are on the <Link to="/call-records">call records</Link> page.
        </span>
      </div>
      {removing ? (
        <Confirm
          title="Remove your receiver?"
          confirm="Remove"
          onClose={() => setRemoving(false)}
          onConfirm={() => void remove()}
          message="Its token and signing secret go with it. The operator's receiver, if there is one, still gets your records. Deliveries already queued are kept."
        />
      ) : null}
    </>
  );
}

/** What the organisation's records are doing now, in a sentence. */
export function inUse(read: CdrDeliveryRead | null): string {
  if (!read) return "Reading where call records go…";
  const operator = read.deployment_url ? ` The operator's receiver, ${read.deployment_url}, gets them as well.` : "";
  if (read.own_in_use) return `Call records are sent to your receiver, ${read.own?.url}.${operator}`;
  if (read.own && !read.own.enabled) return `Your receiver is switched off, so it gets nothing.${operator}`;
  if (read.own) return `Your receiver is set, but the operator does not allow organisations their own, so it gets nothing.${operator}`;
  return read.deployment_url
    ? `You have no receiver of your own. The operator's receiver, ${read.deployment_url}, gets your records.`
    : "No receiver is set, so no record is sent anywhere. Records are still kept and can be pulled by cursor.";
}

function OwnForm({
  own,
  onSaved,
}: {
  own: CdrDeliveryRead["own"];
  onSaved: (written: CdrDeliveryRead & { signing_secret: string | null }) => void;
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
      const written = await api.cdrDelivery.set({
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
        hint="Where each record is sent. https:// anywhere, or http:// only inside a private network the operator named for plain connections."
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
          own?.has_token
            ? "Stored. Leave blank to keep it; type a new one to replace it. It cannot be read back."
            : "Sent as Authorization: Bearer with every record. It cannot be read back once saved."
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
        label="Send records to this receiver"
        hint="Off keeps it written down and sends nothing to it."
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

/** The organisation's deliveries to its own receiver, newest first. */
function Deliveries() {
  const [filter, setFilter] = useState<CdrDeliveryState | "">("");
  const [deliveries, setDeliveries] = useState<Delivery[] | null>(null);
  const [more, setMore] = useState<number | undefined>(undefined);
  const [resending, setResending] = useState<Delivery | null>(null);

  const load = useCallback(async () => {
    try {
      const page = await api.cdrDelivery.deliveries({ state: filter === "" ? undefined : filter, limit: DELIVERY_PAGE });
      setDeliveries(page);
      setMore(nextDeliveryPage(page));
    } catch (error) {
      setDeliveries([]);
      toastError(error);
    }
  }, [filter]);

  useEffect(() => {
    setDeliveries(null);
    void load();
  }, [load]);

  const older = async () => {
    try {
      const page = await api.cdrDelivery.deliveries({
        state: filter === "" ? undefined : filter,
        limit: DELIVERY_PAGE,
        before: more,
      });
      setDeliveries((shown) => [...(shown ?? []), ...page]);
      setMore(nextDeliveryPage(page));
    } catch (error) {
      toastError(error);
    }
  };

  const resend = async (delivery: Delivery) => {
    try {
      await api.cdrDelivery.resend(delivery.id);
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
        <h2>Deliveries</h2>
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
      {deliveries === null ? (
        <div className="loading">Loading…</div>
      ) : deliveries.length === 0 ? (
        <Empty title="No deliveries">A record appears here once your receiver has been sent one.</Empty>
      ) : (
        <>
          <DeliveryTable deliveries={deliveries} onResend={setResending} />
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
          message="The record goes to the receiver once more, from the start, with the attempts counted afresh."
        />
      ) : null}
    </div>
  );
}

/** The deliveries, a row each; the operator's list adds the receiver each went to. */
export function DeliveryTable({
  deliveries,
  onResend,
  operator = false,
}: {
  deliveries: Delivery[];
  onResend: (delivery: Delivery) => void;
  operator?: boolean;
}) {
  return (
    <table className="table">
      <thead>
        <tr>
          <th>Queued</th>
          <th>Record</th>
          {operator ? <th>Receiver</th> : null}
          <th>State</th>
          <th style={{ textAlign: "right" }}>Tries</th>
          <th />
        </tr>
      </thead>
      <tbody>
        {deliveries.map((delivery) => (
          <tr key={delivery.id}>
            <td className="faint" title={delivery.queued_at}>
              {ago(delivery.queued_at)}
            </td>
            <td className="mono" title={delivery.cdr_id ?? undefined}>
              {delivery.cdr_id ? delivery.cdr_id.slice(0, 8) : "not made yet"}
            </td>
            {operator ? <td>{delivery.receiver === "deployment" ? "Operator" : "Organisation"}</td> : null}
            <td>
              <div className="stack-tight">
                <span className={`pill ${deliveryTone(delivery.state)}`}>{deliveryStateLabel(delivery.state)}</span>
                {delivery.last_error ? (
                  <span className="faint" style={{ fontSize: 12.5 }}>
                    {delivery.last_status ? `${delivery.last_status}: ` : ""}
                    {delivery.last_error}
                  </span>
                ) : null}
              </div>
            </td>
            <td className="mono" style={{ textAlign: "right" }}>
              {delivery.attempts}
            </td>
            <td>
              <button
                className="btn"
                type="button"
                disabled={!canResendDelivery(delivery)}
                title={whyNotResentDelivery(delivery) ?? undefined}
                onClick={() => onResend(delivery)}
              >
                Resend
              </button>
            </td>
          </tr>
        ))}
      </tbody>
    </table>
  );
}
