// The operators of this siphon-pbx. All of them are equal: any operator invites another with a
// one-time link, or removes another. Nobody removes themselves, which is what keeps at least one.

import { type FormEvent, useCallback, useEffect, useState } from "react";
import { api } from "../api/client";
import type { Invitation, Operator, OperatorRecord } from "../api/types";
import { Field } from "../components/Fields";
import { Icon } from "../components/Icon";
import { Confirm, Modal } from "../components/Modal";
import { Topbar } from "../components/Page";
import { toast, toastError } from "../components/Toasts";
import { day } from "../format";
import { inviteNotice } from "../invites";

const EMAIL = /^[^@\s]+@[^@\s]+$/;

export function Operators({ me }: { me: Operator }) {
  const [operators, setOperators] = useState<OperatorRecord[] | null>(null);
  const [inviting, setInviting] = useState(false);
  const [removing, setRemoving] = useState<OperatorRecord | null>(null);

  const load = useCallback(() => {
    api.operator.operators.list().then(setOperators, toastError);
  }, []);

  useEffect(load, [load]);

  const remove = async (operator: OperatorRecord) => {
    try {
      await api.operator.operators.remove(operator.id);
      toast(`${operator.name} removed`);
    } catch (error) {
      toastError(error);
    }
    load();
  };

  return (
    <>
      <Topbar
        title="Operators"
        note={operators ? `${operators.length} on this siphon-pbx` : undefined}
        actions={
          <button className="btn primary" type="button" onClick={() => setInviting(true)}>
            <Icon name="plus" size={14} strokeWidth={1.8} />
            Invite operator
          </button>
        }
      />
      <div className="page">
        <div className="card" style={{ overflow: "hidden" }}>
          {!operators ? (
            <div className="loading">Loading…</div>
          ) : (
            <table className="table">
              <thead>
                <tr>
                  <th>Operator</th>
                  <th>E-mail address</th>
                  <th style={{ width: 140 }}>Since</th>
                  <th style={{ width: 110 }} />
                </tr>
              </thead>
              <tbody>
                {operators.map((operator) => (
                  <tr key={operator.id}>
                    <td style={{ fontWeight: 500 }}>{operator.name}</td>
                    <td className="mono muted">{operator.email}</td>
                    <td className="mono muted">{day(operator.created_at)}</td>
                    <td style={{ textAlign: "right" }}>
                      {operator.id === me.operator_id ? (
                        <span className="pill idle">You</span>
                      ) : (
                        <button className="btn small danger" type="button" onClick={() => setRemoving(operator)}>
                          Remove
                        </button>
                      )}
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          )}
        </div>
        <p className="faint" style={{ fontSize: 12.5, marginTop: 10 }}>
          Every operator can create organisations, enter them and read every call's capture. Nobody removes their own
          account; another operator can.
        </p>
      </div>
      {inviting ? (
        <InviteOperator
          onClose={() => {
            setInviting(false);
            load();
          }}
        />
      ) : null}
      {removing ? (
        <Confirm
          title={`Remove ${removing.name}?`}
          message={`${removing.email} is signed out everywhere at once and can no longer sign in here. Invite links they issued that nobody has used stop working.`}
          confirm="Remove operator"
          onConfirm={() => void remove(removing)}
          onClose={() => setRemoving(null)}
        />
      ) : null}
    </>
  );
}

function InviteOperator({ onClose }: { onClose: () => void }) {
  const [email, setEmail] = useState("");
  const [invitation, setInvitation] = useState<Invitation | null>(null);
  const [busy, setBusy] = useState(false);
  const canCopy = window.isSecureContext && typeof navigator.clipboard?.writeText === "function";

  const submit = async (event: FormEvent) => {
    event.preventDefault();
    setBusy(true);
    try {
      setInvitation(await api.operator.operators.invite(email.trim()));
    } catch (error) {
      toastError(error);
    } finally {
      setBusy(false);
    }
  };

  const copy = async (link: string) => {
    try {
      await navigator.clipboard.writeText(link);
      toast("Invite link copied");
    } catch (error) {
      toastError(error);
    }
  };

  const notice = invitation ? inviteNotice(invitation, day(invitation.expires_at)) : null;

  return (
    <Modal title="Invite an operator" onClose={onClose}>
      {invitation && notice ? (
        <div className="stack">
          <div className={`notice ${notice.tone}`} role={notice.tone === "warn" ? "alert" : undefined}>
            <Icon name={notice.icon} />
            <span>{notice.text}</span>
          </div>
          <div className="row">
            <input className="input mono" readOnly value={invitation.link} onFocus={(event) => event.currentTarget.select()} aria-label="Invite link" />
            {canCopy ? (
              <button className="btn" type="button" onClick={() => void copy(invitation.link)}>
                Copy
              </button>
            ) : null}
          </div>
          <div className="panel-foot">
            <button className="btn primary" type="button" onClick={onClose}>
              Done
            </button>
          </div>
        </div>
      ) : (
        <form className="stack" onSubmit={submit}>
          <p className="muted" style={{ margin: 0 }}>
            The link opens this address, where they choose their name and password. It works once and expires after two
            days. It is emailed to them when the default mail server is set up, and shown here once either way.
            Inviting the same address again makes an earlier link stop working and sends a new one.
          </p>
          <Field label="E-mail address" hint="They sign in with this.">
            <input className="input" type="email" placeholder="operator@example.com" value={email} onChange={(event) => setEmail(event.target.value)} autoFocus />
          </Field>
          <div className="panel-foot" style={{ marginTop: 4 }}>
            <button className="btn" type="button" onClick={onClose}>
              Cancel
            </button>
            <button className="btn primary" type="submit" disabled={busy || !EMAIL.test(email.trim())}>
              Invite
            </button>
          </div>
        </form>
      )}
    </Modal>
  );
}
