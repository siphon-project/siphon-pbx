// The operator's API tokens: what a program presents, as `Authorization: Bearer`, to act as the operator who
// issued it at the operator address, within its scopes. Issued and revoked only here, in a session.

import { type FormEvent, useCallback, useEffect, useState } from "react";
import { api } from "../api/client";
import type { IssuedOperatorToken, OperatorToken, OperatorTokenScope } from "../api/types";
import { Field } from "../components/Fields";
import { Icon } from "../components/Icon";
import { Confirm, Modal } from "../components/Modal";
import { Empty, Topbar } from "../components/Page";
import { toast, toastError } from "../components/Toasts";
import { ago, day } from "../format";
import { NEVER_WITH_A_TOKEN, OPERATOR_SCOPES, scopeLabels, tokenState } from "../operatorTokens";
import { DEFAULT_LIFETIME, LIFETIMES } from "../tokens";

export function OperatorTokens() {
  const [tokens, setTokens] = useState<OperatorToken[] | null>(null);
  const [issuing, setIssuing] = useState(false);
  const [issued, setIssued] = useState<IssuedOperatorToken | null>(null);
  const [revoking, setRevoking] = useState<OperatorToken | null>(null);

  const load = useCallback(() => {
    api.operator.tokens.list().then(setTokens, toastError);
  }, []);
  useEffect(load, [load]);

  const revoke = async (token: OperatorToken) => {
    try {
      await api.operator.tokens.revoke(token.id);
      toast(`${token.name} no longer works`);
    } catch (error) {
      toastError(error);
    } finally {
      load();
    }
  };

  const working = tokens?.filter((token) => token.revoked_at === null).length;

  return (
    <>
      <Topbar
        title="API tokens"
        note={working !== undefined ? `${working} not revoked` : undefined}
        actions={
          <button className="btn primary" type="button" onClick={() => setIssuing(true)}>
            <Icon name="plus" size={14} strokeWidth={1.8} />
            New token
          </button>
        }
      />
      <div className="page stack">
        <div className="notice info">
          <Icon name="key" />
          <span>
            A token lets a program, such as a provisioning system, act as the operator who issued it at the operator address,
            within its scopes. It is sent as <span className="mono">Authorization: Bearer</span>, and every change it makes is
            in the audit log under that operator and the token's name. {NEVER_WITH_A_TOKEN}
          </span>
        </div>
        <div className="card table-card">
          {tokens === null ? (
            <div className="loading">Loading…</div>
          ) : tokens.length === 0 ? (
            <Empty title="No tokens yet">
              <span>Issue one for each program, so each can be revoked on its own.</span>
            </Empty>
          ) : (
            <table className="table">
              <thead>
                <tr>
                  <th>Name</th>
                  <th style={{ width: 170 }}>Issued</th>
                  <th style={{ width: 130 }}>Last used</th>
                  <th style={{ width: 150 }}>Expires</th>
                  <th />
                </tr>
              </thead>
              <tbody>
                {tokens.map((token) => {
                  const state = tokenState(token);
                  return (
                    <tr key={token.id}>
                      <td>
                        <span className="stack-tight" style={{ gap: 0 }}>
                          <span style={{ fontWeight: 500 }}>{token.name}</span>
                          <span className="faint mono">
                            …{token.hint} · {scopeLabels(token.scopes)}
                          </span>
                        </span>
                      </td>
                      <td>
                        <span className="stack-tight" style={{ gap: 0 }}>
                          <span>{ago(token.created_at)}</span>
                          <span className="faint">acts as {token.created_by}</span>
                        </span>
                      </td>
                      <td className="muted">{token.last_used_at ? ago(token.last_used_at) : "never"}</td>
                      <td>
                        {state === "revoked" ? (
                          <span className="pill warn">revoked</span>
                        ) : state === "expired" ? (
                          <span className="pill warn">expired</span>
                        ) : (
                          <span className="muted">{day(token.expires_at)}</span>
                        )}
                      </td>
                      <td className="actions">
                        {state === "revoked" ? null : (
                          <button className="link danger" type="button" onClick={() => setRevoking(token)}>
                            Revoke
                          </button>
                        )}
                      </td>
                    </tr>
                  );
                })}
              </tbody>
            </table>
          )}
        </div>
      </div>
      {issuing ? (
        <IssueToken
          onIssued={(token) => {
            setIssuing(false);
            setIssued(token);
            load();
          }}
          onClose={() => setIssuing(false)}
        />
      ) : null}
      {issued ? <IssuedToken token={issued} onClose={() => setIssued(null)} /> : null}
      {revoking ? (
        <Confirm
          title={`Revoke ${revoking.name}?`}
          message="It stops working at once. A program using it has to be given a new token."
          confirm="Revoke"
          onConfirm={() => void revoke(revoking)}
          onClose={() => setRevoking(null)}
        />
      ) : null}
    </>
  );
}

function IssueToken({ onIssued, onClose }: { onIssued: (token: IssuedOperatorToken) => void; onClose: () => void }) {
  const [name, setName] = useState("");
  const [scopes, setScopes] = useState<OperatorTokenScope[]>([]);
  const [lifetime, setLifetime] = useState<number>(DEFAULT_LIFETIME);
  const [busy, setBusy] = useState(false);

  const toggle = (scope: OperatorTokenScope, on: boolean) =>
    setScopes((current) => (on ? [...current, scope] : current.filter((chosen) => chosen !== scope)));

  const submit = async (event: FormEvent) => {
    event.preventDefault();
    setBusy(true);
    try {
      onIssued(await api.operator.tokens.issue({ name, scopes, expires_in_days: lifetime }));
    } catch (error) {
      toastError(error);
      setBusy(false);
    }
  };

  return (
    <Modal title="New operator token" onClose={onClose} width={560}>
      <form className="stack" onSubmit={submit}>
        <Field label="Name" hint="What uses it, so you know which token to revoke.">
          <input className="input" value={name} onChange={(event) => setName(event.target.value)} autoFocus placeholder="Provisioning" />
        </Field>
        <Field label="What it may do">
          <span className="stack-tight">
            {OPERATOR_SCOPES.map((entry) => (
              <label key={entry.scope} className="row" style={{ alignItems: "flex-start", gap: 8 }}>
                <input
                  type="checkbox"
                  checked={scopes.includes(entry.scope)}
                  onChange={(event) => toggle(entry.scope, event.target.checked)}
                />
                <span className="stack-tight" style={{ gap: 0 }}>
                  <span>{entry.label}</span>
                  <span className="faint">{entry.opens}</span>
                </span>
              </label>
            ))}
          </span>
        </Field>
        <Field label="Expires after">
          <select className="select" value={lifetime} onChange={(event) => setLifetime(Number(event.target.value))}>
            {LIFETIMES.map((days) => (
              <option key={days} value={days}>
                {days} days
              </option>
            ))}
          </select>
        </Field>
        <div className="panel-foot" style={{ marginTop: 4 }}>
          <button className="btn" type="button" onClick={onClose}>
            Cancel
          </button>
          <button className="btn primary" type="submit" disabled={busy || !name.trim() || scopes.length === 0}>
            Issue token
          </button>
        </div>
      </form>
    </Modal>
  );
}

/** A token just issued. This is the only time it is shown. */
function IssuedToken({ token, onClose }: { token: IssuedOperatorToken; onClose: () => void }) {
  const canCopy = window.isSecureContext && typeof navigator.clipboard?.writeText === "function";
  const copy = async () => {
    try {
      await navigator.clipboard.writeText(token.token);
      toast("Token copied");
    } catch (error) {
      toastError(error);
    }
  };
  return (
    <Modal title={token.name} onClose={onClose} width={560}>
      <div className="stack">
        <div className="notice info">
          <Icon name="lock" />
          <span>Copy the token now. It is shown only here; if it is lost, issue a new one and revoke this.</span>
        </div>
        <dl className="review">
          <dt>Token</dt>
          <dd>
            <span className="row">
              <input className="input mono" readOnly value={token.token} onFocus={(event) => event.currentTarget.select()} aria-label="Token" />
              {canCopy ? (
                <button className="btn small" type="button" onClick={() => void copy()}>
                  Copy
                </button>
              ) : null}
            </span>
          </dd>
          <dt>Sent as</dt>
          <dd className="mono">Authorization: Bearer …{token.hint}</dd>
          <dt>May</dt>
          <dd>{scopeLabels(token.scopes)}</dd>
          <dt>Expires</dt>
          <dd>{day(token.expires_at)}</dd>
        </dl>
        <div className="panel-foot" style={{ marginTop: 4 }}>
          <button className="btn primary" type="button" onClick={onClose}>
            Done
          </button>
        </div>
      </div>
    </Modal>
  );
}
