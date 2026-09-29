// A mail server's settings, a test message and removing it: the same form for the operator's instance
// default and for an organisation's own server. What each of those says around it is its own.

import { useEffect, useState } from "react";
import type { MailSecurity, MailTestSent, MailTransport, MailTransportSettings } from "../api/types";
import { DEFAULT_PORTS, type MailForm, SECURITY_LABELS, mailForm, mailProblems, mailSettings } from "../mail";
import { Field } from "./Fields";
import { Icon } from "./Icon";
import { Confirm } from "./Modal";
import { toast, toastError } from "./Toasts";

export function MailServer({
  stored,
  readOnly,
  canSetPassword,
  canRemove,
  save,
  remove,
  sendTest,
  removeMessage,
  testable,
}: {
  stored: MailTransport | null;
  /** Why this session may not change it, or null when it may; read-only shows the settings and the reason. */
  readOnly: string | null;
  /** Whether this session may send a password; an operator acting as the organisation may not. */
  canSetPassword: boolean;
  /** Whether this session may remove it. */
  canRemove: boolean;
  save: (settings: MailTransportSettings) => Promise<void>;
  remove: () => Promise<void>;
  sendTest: (to: string) => Promise<MailTestSent>;
  /** What removing it means, said in the confirmation. */
  removeMessage: string;
  /** Whether any server applies, so a test has somewhere to go. */
  testable: boolean;
}) {
  const [form, setForm] = useState<MailForm>(mailForm(stored));
  const [busy, setBusy] = useState(false);
  const [removing, setRemoving] = useState(false);
  const [testTo, setTestTo] = useState("");
  const [testResult, setTestResult] = useState<{ ok: boolean; text: string } | null>(null);

  useEffect(() => {
    setForm(mailForm(stored));
  }, [stored]);

  const problems = mailProblems(form, stored?.has_password ?? false);

  const choose = (security: MailSecurity) => {
    // Follow the usual port while the administrator has not typed one of their own.
    const usual = Object.values(DEFAULT_PORTS).map(String).includes(form.port.trim());
    setForm({ ...form, security, port: usual ? String(DEFAULT_PORTS[security]) : form.port });
  };

  const submit = async () => {
    setBusy(true);
    try {
      await save(mailSettings(form));
      toast("Mail server saved");
    } catch (error) {
      toastError(error);
    } finally {
      setBusy(false);
    }
  };

  const confirmRemove = async () => {
    setBusy(true);
    try {
      await remove();
      setRemoving(false);
      toast("Mail server removed");
    } catch (error) {
      toastError(error);
    } finally {
      setBusy(false);
    }
  };

  const test = async () => {
    setBusy(true);
    setTestResult(null);
    try {
      const sent = await sendTest(testTo.trim());
      setTestResult({
        ok: true,
        text: `The server at ${sent.server} took it, from ${sent.from_address}. Check the inbox, and the spam folder.`,
      });
    } catch (error) {
      // The server's own words are the useful part: they say which setting to fix.
      setTestResult({ ok: false, text: error instanceof Error ? error.message : String(error) });
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="stack">
      {readOnly ? (
        <div className="notice">
          <Icon name="lock" />
          <span>{readOnly}</span>
        </div>
      ) : null}
      <div className="row" style={{ gap: 12, alignItems: "flex-start" }}>
        <div style={{ flex: 3 }}>
          <Field label="Host">
            <input
              className="input mono"
              placeholder="smtp.example.com"
              value={form.host}
              disabled={readOnly !== null}
              onChange={(event) => setForm({ ...form, host: event.target.value })}
            />
          </Field>
        </div>
        <div style={{ flex: 1 }}>
          <Field label="Port">
            <input
              className="input mono"
              inputMode="numeric"
              value={form.port}
              disabled={readOnly !== null}
              onChange={(event) => setForm({ ...form, port: event.target.value })}
            />
          </Field>
        </div>
      </div>
      <Field
        label="Protection"
        hint="STARTTLS here is required, never merely attempted: a server that does not offer it gets no password and no message. Certificates are always checked."
      >
        <select
          className="select"
          value={form.security}
          disabled={readOnly !== null}
          onChange={(event) => choose(event.target.value as MailSecurity)}
        >
          {(Object.keys(SECURITY_LABELS) as MailSecurity[]).map((security) => (
            <option key={security} value={security}>
              {SECURITY_LABELS[security]}
            </option>
          ))}
        </select>
      </Field>
      <div className="row" style={{ gap: 12, alignItems: "flex-start" }}>
        <div style={{ flex: 1 }}>
          <Field label="User name" hint="Leave blank for a server that takes mail without signing in.">
            <input
              className="input mono"
              autoComplete="off"
              value={form.username}
              disabled={readOnly !== null}
              onChange={(event) => setForm({ ...form, username: event.target.value })}
            />
          </Field>
        </div>
        <div style={{ flex: 1 }}>
          <Field
            label={stored?.has_password ? "Replace the password" : "Password"}
            hint={stored?.has_password ? "Stored. It never comes back out; leave blank to keep it." : undefined}
          >
            <input
              className="input mono"
              type="password"
              autoComplete="new-password"
              placeholder={stored?.has_password ? "unchanged" : ""}
              value={form.password}
              disabled={readOnly !== null || !canSetPassword}
              onChange={(event) => setForm({ ...form, password: event.target.value })}
            />
          </Field>
        </div>
      </div>
      <div className="row" style={{ gap: 12, alignItems: "flex-start" }}>
        <div style={{ flex: 1 }}>
          <Field label="Send from" hint="The server must be allowed to send as this address.">
            <input
              className="input mono"
              placeholder="pbx@example.com"
              value={form.fromAddress}
              disabled={readOnly !== null}
              onChange={(event) => setForm({ ...form, fromAddress: event.target.value })}
            />
          </Field>
        </div>
        <div style={{ flex: 1 }}>
          <Field label="Sender name">
            <input
              className="input"
              placeholder="Example Office"
              value={form.fromName}
              disabled={readOnly !== null}
              onChange={(event) => setForm({ ...form, fromName: event.target.value })}
            />
          </Field>
        </div>
      </div>
      {!readOnly && problems.length ? (
        <div className="notice warn">
          <Icon name="warning" />
          <span>{problems[0]}</span>
        </div>
      ) : null}
      {!readOnly ? (
        <div className="panel-foot">
          <button className="btn primary" type="button" disabled={busy || problems.length > 0} onClick={() => void submit()}>
            {busy ? "Saving…" : "Save"}
          </button>
          {stored && canRemove ? (
            <button className="btn" type="button" disabled={busy} onClick={() => setRemoving(true)}>
              Remove
            </button>
          ) : null}
        </div>
      ) : null}

      {!readOnly && testable ? (
        <div className="stack-tight">
          <Field label="Send a test" hint="A short message saying it is a test, through the server mail leaves by now.">
            <div className="row" style={{ gap: 8 }}>
              <input
                className="input mono"
                placeholder="you@example.com"
                value={testTo}
                onChange={(event) => setTestTo(event.target.value)}
              />
              <button className="btn" type="button" disabled={busy || !testTo.trim()} onClick={() => void test()}>
                <Icon name="mail" />
                Send
              </button>
            </div>
          </Field>
          {testResult ? (
            <div className={`notice ${testResult.ok ? "ok" : "warn"}`}>
              <Icon name={testResult.ok ? "check" : "warning"} />
              <span>{testResult.text}</span>
            </div>
          ) : null}
        </div>
      ) : null}

      {removing ? (
        <Confirm
          title="Remove this mail server?"
          message={removeMessage}
          confirm="Remove"
          onConfirm={() => void confirmRemove()}
          onClose={() => setRemoving(false)}
        />
      ) : null}
    </div>
  );
}
