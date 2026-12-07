// Passkeys of the signed-in account, in an organisation's app and the operator console alike: adding one
// under a name, renaming one, and deleting one with the password. A passkey signs in without the password or
// the authenticator app's code: an organisation's on all of its hostnames, an operator's at the operator
// address. One made for an address its account's passkeys are no longer made for says so, and can be deleted.

import { type FormEvent, useEffect, useState } from "react";
import type { PasskeysApi } from "../api/client";
import type { Passkey } from "../api/types";
import {
  createPasskey,
  passkeyFailure,
  passkeyNameProblem,
  passkeyStanding,
  passkeysUnavailable,
  passkeyUse,
} from "../passkeys";
import { passwordProblem } from "../secondFactor";
import { factorRefusal } from "../secondFactorStanding";
import { Field } from "./Fields";
import { Icon } from "./Icon";
import { Modal } from "./Modal";
import { toast, toastError } from "./Toasts";

type View =
  | { view: "loading" }
  | { view: "list"; passkeys: Passkey[] }
  | { view: "add" }
  | { view: "rename"; passkey: Passkey }
  | { view: "delete"; passkey: Passkey };

function Problem({ error }: { error: string | null }) {
  return error ? (
    <div className="notice crit">
      <Icon name="warning" />
      {error}
    </div>
  ) : null;
}

/** Why passkeys cannot be added on this page, said where it matters. */
function Unavailable({ reason }: { reason: string | null }) {
  return reason ? (
    <div className="notice warn">
      <Icon name="lock" />
      <span>{reason}</span>
    </div>
  ) : null;
}

/** `enrolling`: the session may only add a passkey (a required second factor is missing), so renaming and
 *  deleting, which it is refused, are not offered. */
export function Passkeys({ passkeys, onClose, enrolling = false }: { passkeys: PasskeysApi; onClose: () => void; enrolling?: boolean }) {
  const [view, setView] = useState<View>({ view: "loading" });
  const unavailable = passkeysUnavailable(window);

  const load = async () => {
    try {
      setView({ view: "list", passkeys: await passkeys.list() });
    } catch (failure) {
      toastError(failure);
      onClose();
    }
  };

  // Loaded once, when the dialog opens.
  useEffect(() => {
    void load();
  }, []);

  let body;
  switch (view.view) {
    case "loading":
      body = <div className="loading">Loading…</div>;
      break;
    case "list":
      body = (
        <div className="stack">
          <p className="muted" style={{ margin: 0 }}>
            A passkey signs you in with your fingerprint, face or device PIN, without your password or a code from an
            authenticator app.
          </p>
          <Unavailable reason={unavailable} />
          {view.passkeys.length === 0 ? (
            <p className="faint" style={{ margin: 0 }}>
              No passkeys yet.
            </p>
          ) : (
            <ul className="stack" aria-label="Passkeys" style={{ listStyle: "none", margin: 0, padding: 0 }}>
              {view.passkeys.map((passkey) => {
                const standing = passkeyStanding(passkey);
                return (
                  <li key={passkey.id} className="row" style={{ justifyContent: "space-between", gap: 10 }}>
                    <span className="stack-tight" style={{ gap: 0, minWidth: 0 }}>
                      <span style={{ fontWeight: 500 }}>{passkey.name}</span>
                      <span className="faint">
                        <span className="mono">{passkey.hostname}</span> · {passkeyUse(passkey)}
                      </span>
                      {standing ? <span style={{ color: "var(--warn)", fontSize: 12.5 }}>{standing}</span> : null}
                    </span>
                    {enrolling ? null : (
                      <span className="row" style={{ gap: 6 }}>
                        <button className="btn small" type="button" onClick={() => setView({ view: "rename", passkey })}>
                          Rename
                        </button>
                        <button className="btn small danger" type="button" onClick={() => setView({ view: "delete", passkey })}>
                          Delete
                        </button>
                      </span>
                    )}
                  </li>
                );
              })}
            </ul>
          )}
          <div className="panel-foot" style={{ marginTop: 4 }}>
            <button className="btn" type="button" onClick={onClose}>
              Done
            </button>
            <button className="btn primary" type="button" disabled={unavailable !== null} onClick={() => setView({ view: "add" })}>
              <Icon name="plus" />
              Add a passkey
            </button>
          </div>
        </div>
      );
      break;
    case "add":
      body = <AddPasskey passkeys={passkeys} unavailable={unavailable} onDone={() => void load()} />;
      break;
    case "rename":
      body = <Rename passkeys={passkeys} passkey={view.passkey} onDone={() => void load()} />;
      break;
    case "delete":
      body = <Delete passkeys={passkeys} passkey={view.passkey} onDone={() => void load()} />;
      break;
  }

  return (
    <Modal title="Passkeys" onClose={onClose} width={540}>
      {body}
    </Modal>
  );
}

/** A new passkey: its name and the account's password, then the browser's own dialog. The password goes
 *  with the options request and again with the passkey, so a wrong one is refused before the browser makes
 *  a passkey, and a stolen session alone adds none. */
export function AddPasskey({
  passkeys,
  unavailable,
  onDone,
}: {
  passkeys: PasskeysApi;
  unavailable: string | null;
  onDone: () => void;
}) {
  const [name, setName] = useState("");
  const [password, setPassword] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const problem = passkeyNameProblem(name) ?? passwordProblem(password);

  const submit = async (event: FormEvent) => {
    event.preventDefault();
    setBusy(true);
    setError(null);
    try {
      const options = await passkeys.registrationOptions(password);
      await passkeys.add(name.trim(), password, await createPasskey(options));
      toast("Passkey added");
      onDone();
    } catch (failure) {
      // A wrong password (403) is said here, and what was typed stays for another try.
      setError(passkeyFailure(failure));
      setBusy(false);
    }
  };

  return (
    <form className="stack" onSubmit={submit}>
      <p className="muted" style={{ margin: 0 }}>
        Your browser asks where to keep the passkey, and to verify it is you.
      </p>
      <Field label="Name" hint="Which device or key it is, such as Work laptop.">
        <input className="input" value={name} onChange={(event) => setName(event.target.value)} maxLength={80} autoFocus />
      </Field>
      <Field label="Your password" hint="Adding a passkey takes your password, as deleting one does.">
        <input
          className="input"
          type="password"
          value={password}
          onChange={(event) => setPassword(event.target.value)}
          autoComplete="current-password"
        />
      </Field>
      <Unavailable reason={unavailable} />
      <Problem error={error} />
      <div className="panel-foot" style={{ marginTop: 4, alignItems: "center" }}>
        <span className="faint" style={{ marginRight: "auto", fontSize: 12.5 }}>
          {name || password ? (problem ?? "") : ""}
        </span>
        <button className="btn" type="button" onClick={onDone}>
          Back
        </button>
        <button className="btn primary" type="submit" disabled={busy || problem !== null || unavailable !== null}>
          {busy ? "Adding…" : "Add passkey"}
        </button>
      </div>
    </form>
  );
}

/** A passkey's new name. */
function Rename({ passkeys, passkey, onDone }: { passkeys: PasskeysApi; passkey: Passkey; onDone: () => void }) {
  const [name, setName] = useState(passkey.name);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const problem = passkeyNameProblem(name);

  const submit = async (event: FormEvent) => {
    event.preventDefault();
    setBusy(true);
    setError(null);
    try {
      await passkeys.rename(passkey.id, name.trim());
      toast("Passkey renamed");
      onDone();
    } catch (failure) {
      setError(passkeyFailure(failure));
      setBusy(false);
    }
  };

  return (
    <form className="stack" onSubmit={submit}>
      <Field label="Name">
        <input className="input" value={name} onChange={(event) => setName(event.target.value)} maxLength={80} autoFocus />
      </Field>
      <Problem error={error} />
      <div className="panel-foot" style={{ marginTop: 4, alignItems: "center" }}>
        <span className="faint" style={{ marginRight: "auto", fontSize: 12.5 }}>
          {problem ?? ""}
        </span>
        <button className="btn" type="button" onClick={onDone}>
          Back
        </button>
        <button className="btn primary" type="submit" disabled={busy || problem !== null || name.trim() === passkey.name}>
          {busy ? "Renaming…" : "Rename"}
        </button>
      </div>
    </form>
  );
}

/** Deleting a passkey, confirmed with the password. */
function Delete({ passkeys, passkey, onDone }: { passkeys: PasskeysApi; passkey: Passkey; onDone: () => void }) {
  const [password, setPassword] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  const submit = async (event: FormEvent) => {
    event.preventDefault();
    setBusy(true);
    setError(null);
    try {
      await passkeys.remove(passkey.id, password);
      toast("Passkey deleted");
      onDone();
    } catch (failure) {
      // A wrong password (403) is said here, and what was typed stays for another try. So is the refusal to
      // delete the last passkey while a second factor is required (409).
      setError(factorRefusal(failure) ?? passkeyFailure(failure));
      setBusy(false);
    }
  };

  return (
    <form className="stack" onSubmit={submit}>
      <p className="muted" style={{ margin: 0 }}>
        {passkey.name} stops signing you in. Your password and your other passkeys still do.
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
        <button className="btn" type="button" onClick={onDone}>
          Back
        </button>
        <button className="btn danger" type="submit" disabled={busy || passwordProblem(password) !== null}>
          {busy ? "Deleting…" : "Delete passkey"}
        </button>
      </div>
    </form>
  );
}
