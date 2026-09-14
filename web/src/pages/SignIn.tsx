// Signing in, at the operator address or on an organisation's hostname: the same form, a different
// account behind it.

import { type FormEvent, useState } from "react";
import { ApiError } from "../api/client";
import { Field } from "../components/Fields";
import { Icon, Logo } from "../components/Icon";

export function SignIn({
  title,
  note,
  signIn,
}: {
  title: string;
  note: string;
  signIn: (email: string, password: string) => Promise<void>;
}) {
  const [email, setEmail] = useState("");
  const [password, setPassword] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  const submit = async (event: FormEvent) => {
    event.preventDefault();
    setBusy(true);
    setError(null);
    try {
      await signIn(email, password);
    } catch (failure) {
      setError(failure instanceof ApiError ? failure.message : String(failure));
      setBusy(false);
    }
  };

  return (
    <div className="center">
      <form className="card auth-card stack" onSubmit={submit}>
        <div className="row" style={{ gap: 11 }}>
          <Logo />
          <div className="wordmark">
            SIPhon <b>PBX</b>
          </div>
        </div>
        <div>
          <h1 style={{ fontSize: 20 }}>{title}</h1>
          <p className="muted" style={{ margin: "4px 0 0" }}>
            {note}
          </p>
        </div>
        <Field label="E-mail address">
          <input className="input" type="email" autoComplete="username" value={email} onChange={(event) => setEmail(event.target.value)} autoFocus required />
        </Field>
        <Field label="Password">
          <input className="input" type="password" autoComplete="current-password" value={password} onChange={(event) => setPassword(event.target.value)} required />
        </Field>
        {error ? (
          <div className="notice crit">
            <Icon name="warning" />
            {error}
          </div>
        ) : null}
        <button className="btn primary" type="submit" disabled={busy}>
          {busy ? "Signing in…" : "Sign in"}
        </button>
      </form>
    </div>
  );
}
