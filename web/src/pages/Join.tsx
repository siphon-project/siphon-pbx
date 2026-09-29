// Joining an organisation from an invite one of its administrators made: the link carries a token that
// works once, on the organisation's own hostname; the e-mail address and the role are the invite's.

import { type FormEvent, useEffect, useState } from "react";
import { ApiError, api } from "../api/client";
import type { Me, UserInviteDetails } from "../api/types";
import { Field } from "../components/Fields";
import { Icon, Logo } from "../components/Icon";
import { day } from "../format";
import { PASSWORD_RULE, newPasswordProblems } from "../password";

type Invite = { state: "loading" } | { state: "unusable"; message: string } | { state: "open"; details: UserInviteDetails };

export function Join({ token, onDone, onSignIn }: { token: string; onDone: (me: Me) => void; onSignIn: () => void }) {
  const [invite, setInvite] = useState<Invite>({ state: "loading" });
  const [account, setAccount] = useState({ name: "", password: "", repeat: "" });
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  useEffect(() => {
    let active = true;
    api.joinInvite(token).then(
      (details) => {
        if (active) setInvite({ state: "open", details });
      },
      (failure) => {
        if (!active) return;
        setInvite({
          state: "unusable",
          message:
            failure instanceof ApiError && failure.status === 404
              ? "It has been used, it has expired, or it was withdrawn. Ask an administrator for a new one, or sign in if you already have an account."
              : failure instanceof Error
                ? failure.message
                : String(failure),
        });
      },
    );
    return () => {
      active = false;
    };
  }, [token]);

  const problems = [...(account.name.trim() ? [] : ["Enter your name."]), ...newPasswordProblems(account.password, account.repeat)];

  const submit = async (event: FormEvent) => {
    event.preventDefault();
    setBusy(true);
    setError(null);
    try {
      onDone(await api.join(token, account.name.trim(), account.password));
    } catch (failure) {
      setError(failure instanceof ApiError ? failure.message : String(failure));
      setBusy(false);
    }
  };

  const brand = (
    <div className="row" style={{ gap: 11 }}>
      <Logo />
      <div className="wordmark">
        SIPhon <b>PBX</b>
      </div>
    </div>
  );

  if (invite.state === "loading") return <div className="loading">Loading…</div>;
  if (invite.state === "unusable")
    return (
      <div className="center">
        <div className="card auth-card stack" style={{ width: 460 }}>
          {brand}
          <h1 style={{ fontSize: 20 }}>This invite cannot be used</h1>
          <p className="muted" style={{ margin: 0 }}>
            {invite.message}
          </p>
          <button className="btn primary" type="button" onClick={onSignIn}>
            Sign in
          </button>
        </div>
      </div>
    );

  const { details } = invite;
  return (
    <div className="center">
      <form className="card auth-card stack" style={{ width: 460 }} onSubmit={submit}>
        {brand}
        <div>
          <h1 style={{ fontSize: 20 }}>Join {details.organisation.name}</h1>
          <p className="muted" style={{ margin: "4px 0 0" }}>
            {details.role === "admin"
              ? "You are invited as an administrator: you set up its phones, numbers and call flows."
              : "You are invited as a member: you hear the voicemail of the extensions you are given."}{" "}
            The invite works once, until {day(details.expires_at)}.
          </p>
        </div>
        <Field label="E-mail address" hint="You sign in with this. It is the address the invite was made for.">
          <input className="input" type="email" value={details.email} readOnly autoComplete="username" />
        </Field>
        <Field label="Your name">
          <input className="input" value={account.name} onChange={(event) => setAccount({ ...account, name: event.target.value })} autoFocus autoComplete="name" />
        </Field>
        <div className="grid-2">
          <Field label="Password" hint={PASSWORD_RULE}>
            <input className="input" type="password" value={account.password} onChange={(event) => setAccount({ ...account, password: event.target.value })} autoComplete="new-password" />
          </Field>
          <Field label="Again">
            <input className="input" type="password" value={account.repeat} onChange={(event) => setAccount({ ...account, repeat: event.target.value })} autoComplete="new-password" />
          </Field>
        </div>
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
