import { type FormEvent, useState } from "react";
import { ApiError, api } from "../api/client";
import type { Me } from "../api/types";
import { Field } from "../components/Fields";
import { Icon, Logo } from "../components/Icon";

export function SignIn({ onSignedIn }: { onSignedIn: (me: Me) => void }) {
  const [email, setEmail] = useState("");
  const [password, setPassword] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  const submit = async (event: FormEvent) => {
    event.preventDefault();
    setBusy(true);
    setError(null);
    try {
      onSignedIn(await api.signIn(email, password));
    } catch (failure) {
      setError(failure instanceof ApiError ? failure.message : String(failure));
    } finally {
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
          <h1 style={{ fontSize: 20 }}>Sign in</h1>
          <p className="muted" style={{ margin: "4px 0 0" }}>
            With the administrator account made during setup.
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
