// The first start of a siphon-pbx: the account of its first operator, who brings organisations onto
// it. The one-time code is in the link siphon-pbx prints in its log.

import { type FormEvent, useState } from "react";
import { ApiError, api } from "../api/client";
import type { Operator } from "../api/types";
import { Field } from "../components/Fields";
import { Icon, Logo } from "../components/Icon";

export function OperatorSetup({ code: linked, onDone }: { code: string; onDone: (operator: Operator) => void }) {
  const [code, setCode] = useState(linked);
  const [account, setAccount] = useState({ name: "", email: "", password: "", repeat: "" });
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  const problems = [
    ...(account.name.trim() ? [] : ["Enter your name."]),
    ...(/^[^@\s]+@[^@\s]+$/.test(account.email.trim()) ? [] : ["Enter an e-mail address."]),
    ...(account.password.length >= 12 ? [] : ["The password needs at least 12 characters."]),
    ...(account.password === account.repeat ? [] : ["The passwords differ."]),
    ...(code.trim() ? [] : ["Enter the setup code from the siphon-pbx log."]),
  ];

  const submit = async (event: FormEvent) => {
    event.preventDefault();
    setBusy(true);
    setError(null);
    try {
      const { operator } = await api.operator.setup(code.trim(), {
        name: account.name.trim(),
        email: account.email.trim(),
        password: account.password,
      });
      onDone(operator);
    } catch (failure) {
      setError(failure instanceof ApiError ? failure.message : String(failure));
      setBusy(false);
    }
  };

  return (
    <div className="center">
      <form className="card auth-card stack" style={{ width: 460 }} onSubmit={submit}>
        <div className="row" style={{ gap: 11 }}>
          <Logo />
          <div className="wordmark">
            SIPhon <b>PBX</b>
          </div>
        </div>
        <div>
          <h1 style={{ fontSize: 20 }}>Create the operator account</h1>
          <p className="muted" style={{ margin: "4px 0 0" }}>
            The operator runs this siphon-pbx: creates organisations, gives each its own address and invites its first
            administrator. Organisations sign in at their own addresses, never here.
          </p>
        </div>
        <Field label="Your name">
          <input className="input" value={account.name} onChange={(event) => setAccount({ ...account, name: event.target.value })} autoFocus autoComplete="name" />
        </Field>
        <Field label="E-mail address" hint="You sign in with this.">
          <input className="input" type="email" value={account.email} onChange={(event) => setAccount({ ...account, email: event.target.value })} autoComplete="username" />
        </Field>
        <div className="grid-2">
          <Field label="Password" hint="At least 12 characters.">
            <input className="input" type="password" value={account.password} onChange={(event) => setAccount({ ...account, password: event.target.value })} autoComplete="new-password" />
          </Field>
          <Field label="Again">
            <input className="input" type="password" value={account.repeat} onChange={(event) => setAccount({ ...account, repeat: event.target.value })} autoComplete="new-password" />
          </Field>
        </div>
        <Field label="Setup code" hint={linked ? "From the setup link. It works once." : "Printed in the siphon-pbx log with the setup link. It works once."}>
          <input className="input mono" value={code} onChange={(event) => setCode(event.target.value)} spellCheck={false} />
        </Field>
        {error ? (
          <div className="notice crit">
            <Icon name="warning" />
            {error}
          </div>
        ) : null}
        <div className="row">
          <span className="faint" style={{ fontSize: 12.5 }}>
            {problems[0] ?? ""}
          </span>
          <button className="btn primary" type="submit" style={{ marginLeft: "auto" }} disabled={busy || problems.length > 0}>
            {busy ? "Creating…" : "Create account"}
          </button>
        </div>
      </form>
    </div>
  );
}
