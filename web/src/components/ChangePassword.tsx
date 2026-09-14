// Changing your own password, in an organisation's app and the operator console alike. siphon-pbx
// checks the current password and signs out every other session of the account; this one goes on.

import { type FormEvent, useState } from "react";
import { PASSWORD_RULE, passwordChangeProblems } from "../password";
import { Field } from "./Fields";
import { Icon } from "./Icon";
import { Modal } from "./Modal";
import { toast } from "./Toasts";

export function ChangePassword({
  change,
  onClose,
}: {
  change: (currentPassword: string, newPassword: string) => Promise<unknown>;
  onClose: () => void;
}) {
  const [entries, setEntries] = useState({ current: "", password: "", repeat: "" });
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const problems = passwordChangeProblems(entries);

  const submit = async (event: FormEvent) => {
    event.preventDefault();
    setBusy(true);
    setError(null);
    try {
      await change(entries.current, entries.password);
      toast("Password changed. Your other sessions were signed out.");
      onClose();
    } catch (failure) {
      // A wrong current password (403) or a new one the server refuses (422) is said here, and what
      // was typed stays for another try.
      setError(failure instanceof Error ? failure.message : String(failure));
      setBusy(false);
    }
  };

  return (
    <Modal title="Change password" onClose={onClose} width={480}>
      <form className="stack" onSubmit={submit}>
        <p className="muted" style={{ margin: 0 }}>
          Every other session of your account is signed out. You stay signed in here.
        </p>
        <Field label="Current password">
          <input
            className="input"
            type="password"
            value={entries.current}
            onChange={(event) => setEntries({ ...entries, current: event.target.value })}
            autoComplete="current-password"
            autoFocus
          />
        </Field>
        <div className="grid-2">
          <Field label="New password" hint={PASSWORD_RULE}>
            <input
              className="input"
              type="password"
              value={entries.password}
              onChange={(event) => setEntries({ ...entries, password: event.target.value })}
              autoComplete="new-password"
            />
          </Field>
          <Field label="Again">
            <input
              className="input"
              type="password"
              value={entries.repeat}
              onChange={(event) => setEntries({ ...entries, repeat: event.target.value })}
              autoComplete="new-password"
            />
          </Field>
        </div>
        {error ? (
          <div className="notice crit">
            <Icon name="warning" />
            {error}
          </div>
        ) : null}
        <div className="panel-foot" style={{ marginTop: 4, alignItems: "center" }}>
          <span className="faint" style={{ marginRight: "auto", fontSize: 12.5 }}>
            {problems[0] ?? ""}
          </span>
          <button className="btn" type="button" onClick={onClose}>
            Cancel
          </button>
          <button className="btn primary" type="submit" disabled={busy || problems.length > 0}>
            {busy ? "Changing…" : "Change password"}
          </button>
        </div>
      </form>
    </Modal>
  );
}
