// Two-step sign-in for the signed-in account, in an organisation's app and the operator console alike:
// turning it on with an authenticator app, the recovery codes shown once, new codes, and turning it off.
// The app takes the secret key from a QR code of the otpauth link, as text, or through the link itself on the device
// it runs on.

import { type FormEvent, useEffect, useMemo, useState } from "react";
import type { SecondFactorApi } from "../api/client";
import type { Enrolment, SecondFactorStatus } from "../api/types";
import { encodeQr } from "../qr";
import { codeProblem, groupedSecret, passwordProblem, recoveryCodesLeft } from "../secondFactor";
import { factorRefusal } from "../secondFactorStanding";
import { Field } from "./Fields";
import { Icon } from "./Icon";
import { Modal } from "./Modal";
import { QrCodeImage } from "./QrCode";
import { toast, toastError } from "./Toasts";

type View =
  | { view: "loading" }
  | { view: "off" }
  | { view: "enrolling"; enrolment: Enrolment }
  | { view: "codes"; codes: string[]; turnedOn: boolean }
  | { view: "on"; status: SecondFactorStatus }
  | { view: "password"; action: "regenerate" | "disable" };

const canCopy = () => window.isSecureContext && typeof navigator.clipboard?.writeText === "function";

async function copy(text: string, what: string): Promise<void> {
  try {
    await navigator.clipboard.writeText(text);
    toast(`${what} copied`);
  } catch (error) {
    toastError(error);
  }
}

function Problem({ error }: { error: string | null }) {
  return error ? (
    <div className="notice crit">
      <Icon name="warning" />
      {error}
    </div>
  ) : null;
}

const message = (failure: unknown) => (failure instanceof Error ? failure.message : String(failure));

export function TwoStepSignIn({ secondFactor, onClose }: { secondFactor: SecondFactorApi; onClose: () => void }) {
  const [view, setView] = useState<View>({ view: "loading" });
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  const load = async () => {
    try {
      const status = await secondFactor.status();
      setView(status.enabled ? { view: "on", status } : { view: "off" });
    } catch (failure) {
      toastError(failure);
      onClose();
    }
  };

  // Loaded once, when the dialog opens.
  useEffect(() => {
    void load();
  }, []);

  const enrol = async () => {
    setBusy(true);
    setError(null);
    try {
      setView({ view: "enrolling", enrolment: await secondFactor.enrol() });
    } catch (failure) {
      setError(message(failure));
    } finally {
      setBusy(false);
    }
  };

  let body;
  switch (view.view) {
    case "loading":
      body = <div className="loading">Loading…</div>;
      break;
    case "off":
      body = (
        <div className="stack">
          <p className="muted" style={{ margin: 0 }}>
            After your password, signing in asks for a code from an authenticator app on your phone, so a password that
            leaks is not enough to sign in.
          </p>
          <Problem error={error} />
          <div className="panel-foot" style={{ marginTop: 4 }}>
            <button className="btn" type="button" onClick={onClose}>
              Cancel
            </button>
            <button className="btn primary" type="button" disabled={busy} onClick={() => void enrol()}>
              {busy ? "Setting up…" : "Set up"}
            </button>
          </div>
        </div>
      );
      break;
    case "enrolling":
      body = (
        <Enrol
          enrolment={view.enrolment}
          confirm={secondFactor.confirm}
          onConfirmed={(codes) => setView({ view: "codes", codes, turnedOn: true })}
          onClose={onClose}
        />
      );
      break;
    case "codes":
      body = <Codes codes={view.codes} turnedOn={view.turnedOn} onDone={() => void load()} />;
      break;
    case "on":
      body = (
        <div className="stack">
          <div className="notice ok">
            <Icon name="shield" />
            <span>Two-step sign-in is on. {recoveryCodesLeft(view.status.recovery_codes_left)}.</span>
          </div>
          <p className="muted" style={{ margin: 0 }}>
            Signing in asks for a code from your authenticator app after the password, or for one of your recovery codes.
          </p>
          <div className="panel-foot" style={{ marginTop: 4 }}>
            <button className="btn danger" type="button" onClick={() => setView({ view: "password", action: "disable" })}>
              Turn off
            </button>
            <button className="btn" type="button" onClick={() => setView({ view: "password", action: "regenerate" })}>
              New recovery codes
            </button>
            <button className="btn primary" type="button" onClick={onClose}>
              Done
            </button>
          </div>
        </div>
      );
      break;
    case "password":
      body = (
        <WithPassword
          action={view.action}
          secondFactor={secondFactor}
          onRegenerated={(codes) => setView({ view: "codes", codes, turnedOn: false })}
          onDisabled={() => {
            toast("Two-step sign-in turned off");
            setView({ view: "off" });
          }}
          onBack={() => void load()}
        />
      );
      break;
  }

  // While the recovery codes are shown, only their own button closes them, so a stray click or Escape
  // does not lose them.
  return (
    <Modal title="Two-step sign-in" onClose={view.view === "codes" ? () => undefined : onClose} width={500}>
      {body}
    </Modal>
  );
}

/** The secret key for the app, and the code that proves the app holds it. */
function Enrol({
  enrolment,
  confirm,
  onConfirmed,
  onClose,
}: {
  enrolment: Enrolment;
  confirm: SecondFactorApi["confirm"];
  onConfirmed: (codes: string[]) => void;
  onClose: () => void;
}) {
  const [code, setCode] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const problem = codeProblem(code);
  // Only a link longer than the largest QR code holds is refused, and then the key and the link are still there.
  const scannable = useMemo(() => {
    try {
      return encodeQr(enrolment.uri);
    } catch (failure) {
      if (failure instanceof RangeError) return null;
      throw failure;
    }
  }, [enrolment.uri]);
  const link = (
    <a className="link" href={enrolment.uri}>
      open this link
    </a>
  );

  const submit = async (event: FormEvent) => {
    event.preventDefault();
    setBusy(true);
    setError(null);
    try {
      const { recovery_codes } = await confirm(code.replace(/\s/g, ""));
      onConfirmed(recovery_codes);
    } catch (failure) {
      setError(message(failure));
      setBusy(false);
    }
  };

  return (
    <form className="stack" onSubmit={submit}>
      <div className="stack-tight">
        <span className="label">1. Add this account to your authenticator app</span>
        {scannable ? (
          <div className="scan">
            <QrCodeImage code={scannable} label="QR code with the secret key, for your authenticator app" />
            <div className="stack-tight">
              <span>Scan this code with the app.</span>
              <span className="hint">Or type in the secret key below. On the phone the app is on, {link} instead.</span>
            </div>
          </div>
        ) : (
          <span className="hint">
            The link is too long for a QR code, so type in the secret key below. On the phone the app is on, {link}{" "}
            instead.
          </span>
        )}
        <span className="row">
          <input
            className="input mono secret-key"
            readOnly
            value={groupedSecret(enrolment.secret)}
            onFocus={(event) => event.currentTarget.select()}
            aria-label="Secret key"
          />
          {canCopy() ? (
            <button className="btn small" type="button" onClick={() => void copy(enrolment.secret, "Secret key")}>
              Copy
            </button>
          ) : null}
        </span>
        <span className="hint">
          On the phone the app is on, <a className="link" href={enrolment.uri}>open this link</a> instead.
        </span>
      </div>
      <Field label="2. Enter the code the app shows">
        <input
          className="input mono"
          value={code}
          onChange={(event) => setCode(event.target.value)}
          inputMode="numeric"
          autoComplete="one-time-code"
          spellCheck={false}
          autoFocus
        />
      </Field>
      <div className="notice info">
        <Icon name="lock" />
        <span>Turning it on signs out every other session of your account. You stay signed in here.</span>
      </div>
      <Problem error={error} />
      <div className="panel-foot" style={{ marginTop: 4, alignItems: "center" }}>
        <span className="faint" style={{ marginRight: "auto", fontSize: 12.5 }}>
          {code ? (problem ?? "") : ""}
        </span>
        <button className="btn" type="button" onClick={onClose}>
          Cancel
        </button>
        <button className="btn primary" type="submit" disabled={busy || problem !== null}>
          {busy ? "Turning on…" : "Turn on"}
        </button>
      </div>
    </form>
  );
}

/** Recovery codes just made, shown this once. */
function Codes({ codes, turnedOn, onDone }: { codes: string[]; turnedOn: boolean; onDone: () => void }) {
  return (
    <div className="stack">
      <div className="notice ok">
        <Icon name="shield" />
        <span>{turnedOn ? "Two-step sign-in is on." : "New recovery codes are ready. The ones you had no longer work."}</span>
      </div>
      <p className="muted" style={{ margin: 0 }}>
        Keep these recovery codes somewhere safe, apart from your phone. Each one signs you in once without the app. They
        are shown only now.
      </p>
      <ul className="recovery-codes mono" aria-label="Recovery codes">
        {codes.map((code) => (
          <li key={code}>{code}</li>
        ))}
      </ul>
      <div className="panel-foot" style={{ marginTop: 4 }}>
        {canCopy() ? (
          <button className="btn" type="button" onClick={() => void copy(codes.join("\n"), "Recovery codes")}>
            Copy codes
          </button>
        ) : null}
        <button className="btn primary" type="button" onClick={onDone}>
          I have kept them
        </button>
      </div>
    </div>
  );
}

/** New recovery codes or turning it off, each confirmed with the password. */
function WithPassword({
  action,
  secondFactor,
  onRegenerated,
  onDisabled,
  onBack,
}: {
  action: "regenerate" | "disable";
  secondFactor: SecondFactorApi;
  onRegenerated: (codes: string[]) => void;
  onDisabled: () => void;
  onBack: () => void;
}) {
  const [password, setPassword] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  const submit = async (event: FormEvent) => {
    event.preventDefault();
    setBusy(true);
    setError(null);
    try {
      if (action === "disable") {
        await secondFactor.disable(password);
        onDisabled();
      } else {
        const { recovery_codes } = await secondFactor.regenerate(password);
        onRegenerated(recovery_codes);
      }
    } catch (failure) {
      // A wrong password (403) is said here, and what was typed stays for another try. So is the refusal to turn
      // off the last second factor while one is required (409).
      setError(factorRefusal(failure) ?? message(failure));
      setBusy(false);
    }
  };

  return (
    <form className="stack" onSubmit={submit}>
      <p className="muted" style={{ margin: 0 }}>
        {action === "disable"
          ? "Signing in will ask for your password alone, and your recovery codes stop working."
          : "Ten new recovery codes replace the ones you have, which stop working."}
      </p>
      <Field label="Your password">
        <input
          className="input"
          type="password"
          value={password}
          onChange={(event) => setPassword(event.target.value)}
          autoComplete="current-password"
          autoFocus
        />
      </Field>
      <Problem error={error} />
      <div className="panel-foot" style={{ marginTop: 4 }}>
        <button className="btn" type="button" onClick={onBack}>
          Back
        </button>
        <button
          className={action === "disable" ? "btn danger" : "btn primary"}
          type="submit"
          disabled={busy || passwordProblem(password) !== null}
        >
          {action === "disable" ? (busy ? "Turning off…" : "Turn off") : busy ? "Making codes…" : "Make new codes"}
        </button>
      </div>
    </form>
  );
}
