// Signing in, at the operator address or on an organisation's hostname: the same form, a different
// account behind it. For an account with two-step sign-in on, the password is followed by a code from
// its authenticator app or one of its recovery codes. Where the browser can use passkeys, a passkey signs
// in on its own instead of both.

import { type FormEvent, useState } from "react";
import type { AssertionCredentialJSON, PendingSignIn, RequestOptionsJSON, SecondStep, SignInMethods } from "../api/types";
import { Field } from "../components/Fields";
import { Brand } from "../components/Brand";
import { Icon } from "../components/Icon";
import { DEFAULT_METHODS, offers, oidcErrorMessage, oidcStartUrl } from "../oidc";
import { answerWithPasskey, passkeyFailure, passkeysAvailable } from "../passkeys";
import { afterSecondStepFailed, codeProblem, recoveryCodeProblem, type SecondStepMethod, secondStep } from "../secondFactor";

export function SignIn({
  title,
  note,
  signIn,
  completeSignIn,
  passkeyOptions,
  signInWithPasskey,
  methods,
  oidcError,
  returnTo,
  notice,
}: {
  title: string;
  note: string;
  /** Signs in with the password: null once signed in, or the pending sign-in a second step completes. */
  signIn: (email: string, password: string) => Promise<PendingSignIn | null>;
  completeSignIn: (pending: string, step: SecondStep) => Promise<void>;
  /** Options for signing in with a passkey. */
  passkeyOptions: () => Promise<RequestOptionsJSON>;
  /** Signs in with a passkey's answer. */
  signInWithPasskey: (credential: AssertionCredentialJSON) => Promise<void>;
  /** Which ways in this organisation allows: a button for its identity provider where it offers one, and no
   *  password or passkey where it offers nothing else. Null (and the operator's own page) is passwords and
   *  passkeys, as before any provider. */
  methods?: SignInMethods | null;
  /** Why the browser came back from the identity provider refused: the `oidc_error` code of the address. */
  oidcError?: string | null;
  /** The path on this site to go on to once signed in through the identity provider. */
  returnTo?: string;
  /** Said above the form's fields when the person was sent here because their session ended. */
  notice?: string;
}) {
  const offered = offers(methods ?? DEFAULT_METHODS);
  const [email, setEmail] = useState("");
  const [password, setPassword] = useState("");
  const [pending, setPending] = useState<string | null>(null);
  const [method, setMethod] = useState<SecondStepMethod>("code");
  const [code, setCode] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  const submitPassword = async (event: FormEvent) => {
    event.preventDefault();
    setBusy(true);
    setError(null);
    try {
      const asked = await signIn(email, password);
      // Signed in, the page moves on; asked for a second step, the form does.
      if (asked) {
        setPending(asked.pending);
        setPassword("");
        setMethod("code");
        setCode("");
        setBusy(false);
      }
    } catch (failure) {
      setError(failure instanceof Error ? failure.message : String(failure));
      setBusy(false);
    }
  };

  const submitCode = async (event: FormEvent) => {
    event.preventDefault();
    if (!pending) return;
    setBusy(true);
    setError(null);
    try {
      await completeSignIn(pending, secondStep(method, code));
    } catch (failure) {
      const next = afterSecondStepFailed(failure);
      if (next.startOver) {
        setPending(null);
        setCode("");
      }
      setError(next.message);
      setBusy(false);
    }
  };

  const submitPasskey = async () => {
    setBusy(true);
    setError(null);
    try {
      // Signed in, the page moves on.
      await signInWithPasskey(await answerWithPasskey(await passkeyOptions()));
    } catch (failure) {
      setError(passkeyFailure(failure));
      setBusy(false);
    }
  };

  const startOver = () => {
    setPending(null);
    setCode("");
    setError(null);
  };

  const switchMethod = () => {
    setMethod(method === "code" ? "recovery" : "code");
    setCode("");
    setError(null);
  };

  const problem = method === "code" ? codeProblem(code) : recoveryCodeProblem(code);

  return (
    <div className="center">
      <form className="card auth-card stack" onSubmit={pending ? submitCode : submitPassword}>
        <Brand />
        <div>
          <h1 style={{ fontSize: 20 }}>{pending ? "Two-step sign-in" : title}</h1>
          <p className="muted" style={{ margin: "4px 0 0" }}>
            {!pending
              ? note
              : method === "code"
                ? "Enter the code your authenticator app shows for this account."
                : "Enter one of the recovery codes you kept. Each one works once."}
          </p>
        </div>
        {notice && !pending && !error ? (
          <div className="notice info">
            <span>{notice}</span>
          </div>
        ) : null}
        {pending ? (
          <Field label={method === "code" ? "Code" : "Recovery code"}>
            <input
              key={method}
              className="input mono"
              value={code}
              onChange={(event) => setCode(event.target.value)}
              inputMode={method === "code" ? "numeric" : "text"}
              autoComplete={method === "code" ? "one-time-code" : "off"}
              spellCheck={false}
              autoFocus
              required
            />
          </Field>
        ) : offered.form ? (
          <>
            <Field label="E-mail address">
              <input className="input" type="email" autoComplete="username webauthn" value={email} onChange={(event) => setEmail(event.target.value)} autoFocus required />
            </Field>
            <Field label="Password">
              <input className="input" type="password" autoComplete="current-password" value={password} onChange={(event) => setPassword(event.target.value)} required />
            </Field>
          </>
        ) : null}
        {error || (oidcError && !pending) ? (
          <div className="notice crit">
            <Icon name="warning" />
            {error ?? oidcErrorMessage(oidcError ?? "")}
          </div>
        ) : null}
        {pending || offered.form ? (
          <button className="btn primary" type="submit" disabled={busy || (pending !== null && problem !== null)}>
            {busy ? "Signing in…" : pending ? "Continue" : "Sign in"}
          </button>
        ) : null}
        {!pending && offered.provider ? (
          <a className={offered.providerIsPrimary ? "btn primary" : "btn"} href={oidcStartUrl(returnTo ?? "/")}>
            <Icon name="key" />
            Sign in with your organisation's account
          </a>
        ) : null}
        {!pending && offered.passkey && passkeysAvailable(window) ? (
          <button className="btn" type="button" disabled={busy} onClick={() => void submitPasskey()}>
            <Icon name="passkey" />
            Sign in with a passkey
          </button>
        ) : null}
        {pending ? (
          <div className="row" style={{ justifyContent: "space-between" }}>
            <button className="link" type="button" onClick={switchMethod}>
              {method === "code" ? "Use a recovery code" : "Use the authenticator app"}
            </button>
            <button className="link" type="button" onClick={startOver}>
              Start over
            </button>
          </div>
        ) : null}
      </form>
    </div>
  );
}
