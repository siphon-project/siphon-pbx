import { type FormEvent, useCallback, useEffect, useState } from "react";
import { currentBase } from "../base";
import { api } from "../api/client";
import type { ApiToken, ApiTokenScope, IssuedApiToken } from "../api/types";
import { Field } from "../components/Fields";
import { Icon } from "../components/Icon";
import { Confirm, Modal } from "../components/Modal";
import { Empty, Topbar } from "../components/Page";
import { toast, toastError } from "../components/Toasts";
import { ago, day } from "../format";
import { DEFAULT_LIFETIME, expired, LIFETIMES, mcpEndpoint, scopeSummary, TOKEN_SCOPES } from "../tokens";
import { unavailable, useViewing } from "../view";

export function Tokens() {
  const viewing = useViewing();
  const [tokens, setTokens] = useState<ApiToken[] | null>(null);
  const [issuing, setIssuing] = useState(false);
  const [issued, setIssued] = useState<IssuedApiToken | null>(null);
  const [revoking, setRevoking] = useState<ApiToken | null>(null);

  const load = useCallback(() => {
    api.tokens.list().then(setTokens, toastError);
  }, []);
  useEffect(load, [load]);

  const revoke = async (token: ApiToken) => {
    try {
      await api.tokens.revoke(token.id);
      toast(`${token.name} no longer works`);
    } catch (error) {
      toastError(error);
    } finally {
      load();
    }
  };

  const endpoint = mcpEndpoint(window.location.origin + currentBase());

  return (
    <>
      <Topbar
        title="API tokens"
        note={tokens ? `${tokens.length} ${tokens.length === 1 ? "token" : "tokens"}` : undefined}
        actions={
          <button className="btn primary" type="button" {...unavailable(viewing, "secret")} onClick={() => setIssuing(true)}>
            <Icon name="plus" size={14} strokeWidth={1.8} />
            New token
          </button>
        }
      />
      <div className="page stack">
        <div className="notice info">
          <Icon name="shield" />
          <span>
            A token lets a program, such as an assistant, work with this organisation's call flows through MCP at{" "}
            <span className="mono">{endpoint}</span>. It can read flows, their versions and what they name, and validate
            and simulate a flow. It cannot change anything yet.
          </span>
        </div>
        <div className="card table-card">
          {tokens === null ? (
            <div className="loading">Loading…</div>
          ) : tokens.length === 0 ? (
            <Empty title="No tokens yet">
              <span>Issue one for each program that works with your flows, so each can be revoked on its own.</span>
            </Empty>
          ) : (
            <table className="table">
              <thead>
                <tr>
                  <th>Name</th>
                  <th style={{ width: 150 }}>Created</th>
                  <th style={{ width: 130 }}>Last used</th>
                  <th style={{ width: 150 }}>Expires</th>
                  <th />
                </tr>
              </thead>
              <tbody>
                {tokens.map((token) => (
                  <tr key={token.id}>
                    <td>
                      <span className="stack-tight" style={{ gap: 0 }}>
                        <span style={{ fontWeight: 500 }}>{token.name}</span>
                        <span className="faint mono">
                          …{token.hint} · {token.scopes.map(scopeSummary).join(", ")}
                        </span>
                      </span>
                    </td>
                    <td>
                      <span className="stack-tight" style={{ gap: 0 }}>
                        <span>{ago(token.created_at)}</span>
                        {token.created_by ? <span className="faint">by {token.created_by}</span> : null}
                      </span>
                    </td>
                    <td className="muted">{token.last_used_at ? ago(token.last_used_at) : "never"}</td>
                    <td>
                      {expired(token) ? <span className="pill warn">expired</span> : <span className="muted">{day(token.expires_at)}</span>}
                    </td>
                    <td className="actions">
                      <button className="link danger" type="button" {...unavailable(viewing, "secret")} onClick={() => setRevoking(token)}>
                        Revoke
                      </button>
                    </td>
                  </tr>
                ))}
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
      {issued ? <IssuedToken token={issued} endpoint={endpoint} onClose={() => setIssued(null)} /> : null}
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

function IssueToken({ onIssued, onClose }: { onIssued: (token: IssuedApiToken) => void; onClose: () => void }) {
  const [name, setName] = useState("");
  const [lifetime, setLifetime] = useState<number>(DEFAULT_LIFETIME);
  const [scopes, setScopes] = useState<ApiTokenScope[]>(["flows:read"]);
  const [busy, setBusy] = useState(false);

  const toggle = (scope: ApiTokenScope, on: boolean) =>
    setScopes((current) => (on ? [...current.filter((each) => each !== scope), scope] : current.filter((each) => each !== scope)));

  const submit = async (event: FormEvent) => {
    event.preventDefault();
    setBusy(true);
    try {
      onIssued(await api.tokens.issue({ name, scopes, expires_in_days: lifetime }));
    } catch (error) {
      toastError(error);
      setBusy(false);
    }
  };

  return (
    <Modal title="New API token" onClose={onClose}>
      <form className="stack" onSubmit={submit}>
        <Field label="Name" hint="What uses it, so you know which token to revoke.">
          <input className="input" value={name} onChange={(event) => setName(event.target.value)} autoFocus placeholder="Flow assistant" />
        </Field>
        <Field label="It may" hint="Placing calls costs the organisation money: give it only to a program that needs it.">
          <span className="stack-tight">
            {TOKEN_SCOPES.map((scope) => (
              <label key={scope.scope} className="row" style={{ gap: 8 }}>
                <input
                  type="checkbox"
                  checked={scopes.includes(scope.scope)}
                  onChange={(event) => toggle(scope.scope, event.target.checked)}
                />
                {scope.label}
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

/** A token just issued, with where a program uses it. This is the only time it is shown. */
function IssuedToken({ token, endpoint, onClose }: { token: IssuedApiToken; endpoint: string; onClose: () => void }) {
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
          <dt>MCP endpoint</dt>
          <dd className="mono">{endpoint}</dd>
          <dt>Sent as</dt>
          <dd className="mono">Authorization: Bearer …{token.hint}</dd>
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
