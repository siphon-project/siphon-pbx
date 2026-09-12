// First start: organisation, administrator, extensions, review. The one-time code comes from the
// link siphon-pbx prints in its log.

import { type ReactNode, useMemo, useState } from "react";
import { ApiError, api } from "../api/client";
import type { Me } from "../api/types";
import { Field, SwitchRow } from "../components/Fields";
import { Icon, Logo } from "../components/Icon";
import { useLocation } from "../router";
import { timeZones } from "../timezones";

const STEPS = ["Organisation", "Administrator", "Extensions", "Review"] as const;

function browserZone(): string {
  return Intl.DateTimeFormat().resolvedOptions().timeZone || "UTC";
}

export function SetupWizard({ onDone }: { onDone: (me: Me) => void }) {
  const { query } = useLocation();
  const [step, setStep] = useState(0);
  const [code, setCode] = useState(query.get("code") ?? "");
  const [organisation, setOrganisation] = useState({ name: "", time_zone: browserZone() });
  const [admin, setAdmin] = useState({ name: "", email: "", password: "", repeat: "" });
  const [createExtensions, setCreateExtensions] = useState(true);
  const [range, setRange] = useState({ first: "201", count: 12, names: "" });
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  const names = useMemo(
    () =>
      range.names
        .split("\n")
        .map((name) => name.trim())
        .slice(0, range.count),
    [range.names, range.count],
  );
  const numbers = useMemo(() => {
    const first = Number.parseInt(range.first, 10);
    if (!/^[1-9][0-9]{1,5}$/.test(range.first) || !Number.isFinite(first)) return [];
    return Array.from({ length: Math.max(0, Math.min(range.count, 500)) }, (_, index) => String(first + index));
  }, [range.first, range.count]);

  const problems: string[][] = [
    [
      ...(organisation.name.trim() ? [] : ["Name the organisation."]),
      ...(organisation.time_zone ? [] : ["Choose a time zone."]),
    ],
    [
      ...(admin.name.trim() ? [] : ["Enter your name."]),
      ...(/^[^@\s]+@[^@\s]+$/.test(admin.email.trim()) ? [] : ["Enter an e-mail address."]),
      ...(admin.password.length >= 12 ? [] : ["The password needs at least 12 characters."]),
      ...(admin.password === admin.repeat ? [] : ["The passwords differ."]),
    ],
    createExtensions
      ? [
          ...(numbers.length ? [] : ["The first number is 2 to 6 digits, not starting with 0."]),
          ...(numbers.every((number) => number.length === range.first.length) ? [] : ["The range runs past its number of digits."]),
        ]
      : [],
    code.trim() ? [] : ["Enter the setup code from the siphon-pbx log."],
  ];
  const current = problems[step] ?? [];

  const finish = async () => {
    setBusy(true);
    setError(null);
    try {
      const me = await api.setup({
        code: code.trim(),
        setup: {
          organisation: { name: organisation.name.trim(), time_zone: organisation.time_zone },
          administrator: { name: admin.name.trim(), email: admin.email.trim(), password: admin.password },
          extensions: createExtensions ? { first: range.first, count: range.count, names } : null,
        },
      });
      onDone(me);
    } catch (failure) {
      setError(failure instanceof ApiError ? failure.message : String(failure));
    } finally {
      setBusy(false);
    }
  };

  let body: ReactNode;
  switch (step) {
    case 0:
      body = (
        <div className="stack">
          <Field label="Organisation" hint="Shown in the sidebar and on reports.">
            <input className="input" value={organisation.name} onChange={(event) => setOrganisation({ ...organisation, name: event.target.value })} autoFocus />
          </Field>
          <Field label="Time zone" hint="Schedules start in this zone and the simulator reads clock times in it.">
            <select className="select" value={organisation.time_zone} onChange={(event) => setOrganisation({ ...organisation, time_zone: event.target.value })}>
              {timeZones(organisation.time_zone).map((zone) => (
                <option key={zone} value={zone}>
                  {zone}
                </option>
              ))}
            </select>
          </Field>
        </div>
      );
      break;
    case 1:
      body = (
        <div className="stack">
          <Field label="Your name">
            <input className="input" value={admin.name} onChange={(event) => setAdmin({ ...admin, name: event.target.value })} autoFocus autoComplete="name" />
          </Field>
          <Field label="E-mail address" hint="You sign in with this.">
            <input className="input" type="email" value={admin.email} onChange={(event) => setAdmin({ ...admin, email: event.target.value })} autoComplete="username" />
          </Field>
          <div className="grid-2">
            <Field label="Password" hint="At least 12 characters.">
              <input className="input" type="password" value={admin.password} onChange={(event) => setAdmin({ ...admin, password: event.target.value })} autoComplete="new-password" />
            </Field>
            <Field label="Again">
              <input className="input" type="password" value={admin.repeat} onChange={(event) => setAdmin({ ...admin, repeat: event.target.value })} autoComplete="new-password" />
            </Field>
          </div>
        </div>
      );
      break;
    case 2:
      body = (
        <div className="stack">
          <SwitchRow
            label="Create extensions now"
            hint="Numbers your team's phones will answer on. Rename, add or remove them any time later."
            on={createExtensions}
            onChange={setCreateExtensions}
          />
          {createExtensions ? (
            <>
              <div className="grid-2">
                <Field label="First number">
                  <input className="input mono" value={range.first} onChange={(event) => setRange({ ...range, first: event.target.value.replace(/\D/g, "") })} />
                </Field>
                <Field label="How many" hint={numbers.length ? `Creates ${numbers[0]}–${numbers[numbers.length - 1]}.` : undefined}>
                  <input
                    className="input mono"
                    type="number"
                    min={1}
                    max={500}
                    value={range.count}
                    onChange={(event) => setRange({ ...range, count: Math.max(1, Math.min(500, Number(event.target.value) || 1)) })}
                  />
                </Field>
              </div>
              <Field label={<>Names <span className="faint">optional, one per line</span></>}>
                <textarea className="textarea" rows={4} value={range.names} onChange={(event) => setRange({ ...range, names: event.target.value })} placeholder={"Alex Morgan\nSam Carter\nReception"} />
              </Field>
              <div className="card" style={{ overflow: "hidden", boxShadow: "none" }}>
                <table className="table">
                  <thead>
                    <tr>
                      <th style={{ width: 110 }}>Extension</th>
                      <th>Name</th>
                    </tr>
                  </thead>
                  <tbody>
                    {numbers.slice(0, 5).map((number, index) => (
                      <tr key={number}>
                        <td className="mono">{number}</td>
                        <td>{names[index] || <span className="faint">Extension {number}</span>}</td>
                      </tr>
                    ))}
                    {numbers.length > 5 ? (
                      <tr>
                        <td className="mono faint">
                          {numbers[5]}–{numbers[numbers.length - 1]}
                        </td>
                        <td className="faint">{numbers.length - 5} more</td>
                      </tr>
                    ) : null}
                  </tbody>
                </table>
              </div>
            </>
          ) : null}
        </div>
      );
      break;
    default:
      body = (
        <div className="stack">
          <dl className="review">
            <dt>Organisation</dt>
            <dd>
              {organisation.name} <span className="faint">· {organisation.time_zone}</span>
            </dd>
            <dt>Administrator</dt>
            <dd>
              {admin.name} <span className="faint">· {admin.email}</span>
            </dd>
            <dt>Extensions</dt>
            <dd>{createExtensions && numbers.length ? `${numbers.length}, ${numbers[0]}–${numbers[numbers.length - 1]}` : "none yet"}</dd>
          </dl>
          <Field label="Setup code" hint="Printed in the siphon-pbx log with the setup link. It works once.">
            <input className="input mono" value={code} onChange={(event) => setCode(event.target.value)} spellCheck={false} />
          </Field>
        </div>
      );
  }

  return (
    <div className="setup">
      <aside className="setup-rail">
        <div className="row" style={{ gap: 11 }}>
          <Logo />
          <div className="wordmark">
            SIPhon <b>PBX</b>
          </div>
        </div>
        <div>
          <h1 style={{ fontSize: 19, fontWeight: 650 }}>Set up your phone system</h1>
          <p className="muted" style={{ margin: "6px 0 0" }}>
            A couple of minutes. Nothing reaches a phone until you publish a flow.
          </p>
        </div>
        <ol className="steps">
          {STEPS.map((name, index) => (
            <li key={name} className={index < step ? "done" : index === step ? "current" : ""}>
              <span className="marker">{index < step ? <Icon name="check" size={12} strokeWidth={2.2} /> : index + 1}</span>
              <span className="step-text">
                <span className="step-name">{name}</span>
                <span className="step-note">{index < step ? "Done" : index === step ? "In progress" : index === 2 ? "Optional" : ""}</span>
              </span>
            </li>
          ))}
        </ol>
        <div className={code ? "notice ok" : "notice warn"} style={{ marginTop: "auto" }}>
          <Icon name="lock" />
          <span>{code ? "Setup code found in the link." : "Open the setup link from the siphon-pbx log, or enter its code on the last step."}</span>
        </div>
      </aside>
      <main className="setup-main">
        <div className="setup-body">
          <span className="faint" style={{ fontSize: 12.5 }}>
            Step {step + 1} of {STEPS.length}
          </span>
          <h2 style={{ fontSize: 26, fontWeight: 650, letterSpacing: "-0.02em", margin: "4px 0 6px" }}>{STEPS[step]}</h2>
          <div className="card panel" style={{ marginTop: 18 }}>
            {body}
          </div>
          {error ? (
            <div className="notice crit" style={{ marginTop: 14 }}>
              <Icon name="warning" />
              {error}
            </div>
          ) : null}
          <div className="row" style={{ marginTop: 18 }}>
            {step > 0 ? (
              <button className="btn" type="button" onClick={() => setStep(step - 1)}>
                Back
              </button>
            ) : null}
            <span className="faint" style={{ marginLeft: "auto", fontSize: 12.5 }}>
              {current[0] ?? ""}
            </span>
            {step < STEPS.length - 1 ? (
              <button className="btn primary" type="button" disabled={current.length > 0} onClick={() => setStep(step + 1)}>
                Continue
                <Icon name="chevron" size={14} />
              </button>
            ) : (
              <button className="btn primary" type="button" disabled={current.length > 0 || busy || problems.some((list) => list.length > 0)} onClick={() => void finish()}>
                {busy ? "Setting up…" : "Finish setup"}
              </button>
            )}
          </div>
        </div>
      </main>
    </div>
  );
}
