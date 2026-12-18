// WhatsApp Business Calling: which of the organisation's own numbers take WhatsApp calls, and what the
// organisation does on Meta's side to point a number at this PBX.
//
// The administrator binds, because they hold the business account. A number has to be one of the
// organisation's own, so there is nothing to bind that the server would not accept for a reason the page
// names; and until the deployment names Meta's networks the page says who to ask rather than offering a form
// the server would refuse.

import { type FormEvent, useEffect, useState } from "react";
import { api } from "../api/client";
import type { WhatsAppConnection, WhatsAppNumber } from "../api/types";
import { Icon } from "../components/Icon";
import { Topbar } from "../components/Page";
import { toast, toastError } from "../components/Toasts";
import { metaSteps, sipServer, toWhatsAppNumber } from "../whatsapp";

export function WhatsApp() {
  const [connection, setConnection] = useState<WhatsAppConnection | null>(null);

  useEffect(() => {
    api.whatsapp.get().then(setConnection, toastError);
  }, []);

  const bind = async (number: string, password?: string) => {
    const bound = await api.whatsapp.bind(number, password);
    setConnection((current) =>
      current
        ? {
            ...current,
            numbers: [...current.numbers.filter((kept) => kept.number !== bound.number), bound].sort(byNumber),
          }
        : current,
    );
    toast(password ? `${bound.number} can place WhatsApp calls` : `${bound.number} takes WhatsApp calls`);
  };

  const unbind = async (entry: WhatsAppNumber) => {
    try {
      await api.whatsapp.unbind(entry.number);
      setConnection((current) =>
        current ? { ...current, numbers: current.numbers.filter((kept) => kept.number !== entry.number) } : current,
      );
      toast(`${entry.number} no longer takes WhatsApp calls`);
    } catch (error) {
      toastError(error);
    }
  };

  return (
    <>
      <Topbar title="WhatsApp" note={connection ? (sipServer(connection) ?? undefined) : undefined} />
      <div className="page stack">
        {connection ? (
          <WhatsAppView connection={connection} onBind={bind} onUnbind={(entry) => void unbind(entry)} />
        ) : (
          <div className="loading">Loading…</div>
        )}
      </div>
    </>
  );
}

function byNumber(left: WhatsAppNumber, right: WhatsAppNumber): number {
  return left.number.length - right.number.length || left.number.localeCompare(right.number);
}

/** The page once the connection is known. */
export function WhatsAppView({
  connection,
  onBind,
  onUnbind,
}: {
  connection: WhatsAppConnection;
  onBind: (number: string, password?: string) => Promise<void>;
  onUnbind: (entry: WhatsAppNumber) => void;
}) {
  if (!connection.enabled) {
    return (
      <div className="card panel">
        <div className="notice">
          <Icon name="warning" />
          <span>
            This PBX does not take WhatsApp calls. Your operator names the networks Meta delivers calls from; ask them
            if you need it.
          </span>
        </div>
      </div>
    );
  }
  const steps = metaSteps(connection);
  return (
    <div className="split">
      <div className="stack">
        <div className="card panel stack">
          <div className="panel-head">
            <h2>Business numbers</h2>
          </div>
          <p className="muted" style={{ margin: 0 }}>
            A call to one of these numbers on WhatsApp enters the flow that claims the number, or else your catch-all
            flow. A number must be one of your own numbers first, on the Trunks page. Give a number its SIP password
            from Meta and your flows can also call WhatsApp users from it. Meta applies its own opt-in rules to calls
            a business starts.
          </p>
          {connection.numbers.length ? (
            <div className="stack-tight">
              {connection.numbers.map((entry) => (
                <div key={entry.number} className="list-row">
                  <Icon name="phone" size={15} />
                  <span className="mono">{entry.number}</span>
                  <span className="muted">{entry.has_password ? "takes and places calls" : "takes calls only"}</span>
                  <button className="link danger" type="button" style={{ marginLeft: "auto" }} onClick={() => onUnbind(entry)}>
                    Unbind
                  </button>
                </div>
              ))}
            </div>
          ) : (
            <span className="muted">No number takes WhatsApp calls yet.</span>
          )}
          <BindForm numbers={connection.numbers} onBind={onBind} />
        </div>
      </div>
      <div className="stack">
        <div className="card panel stack">
          <div className="panel-head">
            <h2>On Meta's side</h2>
          </div>
          {steps.length ? (
            <>
              <p className="muted" style={{ margin: 0 }}>
                These steps are Meta's and are done in your own WhatsApp Business account, for each number you bind.
              </p>
              <ol className="teams-steps">
                {steps.map((step) => (
                  <li key={step.title} className="stack-tight">
                    <span className="step-name">{step.title}</span>
                    <span className="muted">{step.detail}</span>
                  </li>
                ))}
              </ol>
            </>
          ) : (
            <div className="notice">
              <Icon name="warning" />
              <span>
                This organisation has no hostname yet, so there is nothing to point Meta at. Ask your operator to give
                it one.
              </span>
            </div>
          )}
        </div>
      </div>
    </div>
  );
}

function BindForm({
  numbers,
  onBind,
}: {
  numbers: WhatsAppNumber[];
  onBind: (number: string, password?: string) => Promise<void>;
}) {
  const [number, setNumber] = useState("");
  const [password, setPassword] = useState("");
  const [busy, setBusy] = useState(false);
  const typed = number.trim() ? toWhatsAppNumber(number) : null;
  const invalid = number.trim() !== "" && typed === null;
  const already = typed !== null && numbers.some((entry) => entry.number === typed);
  // A number that is already bound can be submitted again only to give it a password.
  const submittable = typed !== null && (!already || password !== "");

  const submit = async (event: FormEvent) => {
    event.preventDefault();
    if (!typed || !submittable) return;
    setBusy(true);
    try {
      await onBind(typed, password || undefined);
      setNumber("");
      setPassword("");
    } catch (error) {
      toastError(error);
    } finally {
      setBusy(false);
    }
  };

  return (
    <form className="stack-tight" onSubmit={submit}>
      <div className="row">
        <input
          className={invalid ? "input mono invalid" : "input mono"}
          placeholder="+442079460120"
          value={number}
          onChange={(event) => setNumber(event.target.value)}
          aria-label="The business number"
          spellCheck={false}
        />
        <input
          className="input mono"
          type="password"
          autoComplete="new-password"
          placeholder="SIP password (optional)"
          value={password}
          onChange={(event) => setPassword(event.target.value)}
          aria-label="Meta's SIP password for the number"
          spellCheck={false}
        />
        <button className="btn primary" type="submit" disabled={!submittable || busy}>
          <Icon name="plus" size={14} strokeWidth={1.8} />
          {already ? "Save password" : "Bind"}
        </button>
      </div>
      {invalid ? (
        <span className="hint">The business number in international form: + and the full number, 7 to 15 digits.</span>
      ) : null}
      {already && password === "" ? (
        <span className="hint">This number already takes WhatsApp calls. Enter a password to let it place them.</span>
      ) : null}
      <span className="hint">The password is stored sealed and is never shown again.</span>
    </form>
  );
}
