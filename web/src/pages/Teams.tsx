// Microsoft Teams: which of the organisation's extensions ring a Teams user, and what the organisation does
// in its own Microsoft 365 tenant to make that work.
//
// The administrator binds, because they hold the Teams tenant; the operator only gives the organisation its
// subdomain, since that name lives in the operator's DNS and on the SBC certificate. Until they have, there is
// nothing to bind to, so the page says who to ask rather than offering a form the server would refuse.

import { type FormEvent, useEffect, useState } from "react";
import { api } from "../api/client";
import type { Extension, TeamsConnection, TeamsLine } from "../api/types";
import { Icon } from "../components/Icon";
import { Topbar } from "../components/Page";
import { toast, toastError } from "../components/Toasts";
import { useDirectory } from "../directory";
import { customerSteps, toTeamsNumber } from "../teams";

export function Teams() {
  const directory = useDirectory();
  const [connection, setConnection] = useState<TeamsConnection | null>(null);

  useEffect(() => {
    api.teams.get().then(setConnection, toastError);
  }, []);

  const bind = async (extension: string, number: string) => {
    const bound = await api.teams.bind(extension, number);
    setConnection((current) =>
      current
        ? {
            ...current,
            lines: [...current.lines.filter((line) => line.extension !== bound.extension), bound].sort(byExtension),
          }
        : current,
    );
    toast(`Extension ${bound.extension} rings ${bound.number} in Teams`);
  };

  const unbind = async (line: TeamsLine) => {
    try {
      await api.teams.unbind(line.extension);
      setConnection((current) =>
        current ? { ...current, lines: current.lines.filter((kept) => kept.extension !== line.extension) } : current,
      );
      toast(`Extension ${line.extension} no longer rings in Teams`);
    } catch (error) {
      toastError(error);
    }
  };

  return (
    <>
      <Topbar title="Microsoft Teams" note={connection?.fqdn ?? undefined} />
      <div className="page stack">
        {connection ? (
          <TeamsView
            connection={connection}
            extensions={directory.extensions}
            onBind={bind}
            onUnbind={(line) => void unbind(line)}
          />
        ) : (
          <div className="loading">Loading…</div>
        )}
      </div>
    </>
  );
}

function byExtension(left: TeamsLine, right: TeamsLine): number {
  return left.extension.length - right.extension.length || left.extension.localeCompare(right.extension);
}

/** The page once the connection is known. */
export function TeamsView({
  connection,
  extensions,
  onBind,
  onUnbind,
}: {
  connection: TeamsConnection;
  extensions: Extension[];
  onBind: (extension: string, number: string) => Promise<void>;
  onUnbind: (line: TeamsLine) => void;
}) {
  if (!connection.enabled) {
    return (
      <div className="card panel">
        <div className="notice">
          <Icon name="warning" />
          <span>
            This PBX is not set up for Microsoft Teams. Your operator runs the Direct Routing SBC Teams connects to;
            ask them if you need it.
          </span>
        </div>
      </div>
    );
  }
  if (!connection.fqdn) {
    return (
      <div className="card panel">
        <div className="notice">
          <Icon name="warning" />
          <span>
            This organisation is not connected to Microsoft Teams yet. Ask your operator to connect Teams: they give
            the organisation a subdomain of <span className="mono">{connection.sbc_fqdn}</span>, which your Microsoft
            365 tenant then adds.
          </span>
        </div>
      </div>
    );
  }
  const names = new Map(extensions.map((extension) => [extension.number, extension.name]));
  return (
    <div className="split">
      <div className="stack">
        <div className="card panel stack">
          <div className="panel-head">
            <h2>Teams users</h2>
          </div>
          <p className="muted" style={{ margin: 0 }}>
            An extension bound to a Teams user rings that user in Teams, and only there: its desk phone is not rung.
            A call the user places from Teams leaves as that extension's.
          </p>
          {connection.lines.length ? (
            <div className="stack-tight">
              {connection.lines.map((line) => (
                <div key={line.extension} className="list-row">
                  <Icon name="person" size={15} />
                  <span className="mono">{line.extension}</span>
                  <span>{names.get(line.extension) ?? ""}</span>
                  <span className="mono muted">{line.number}</span>
                  <button className="link danger" type="button" style={{ marginLeft: "auto" }} onClick={() => onUnbind(line)}>
                    Unbind
                  </button>
                </div>
              ))}
            </div>
          ) : (
            <span className="muted">No extension rings a Teams user yet.</span>
          )}
          <BindForm extensions={extensions} lines={connection.lines} onBind={onBind} />
        </div>
      </div>
      <div className="stack">
        <div className="card panel stack">
          <div className="panel-head">
            <h2>In your Microsoft 365 tenant</h2>
          </div>
          <p className="muted" style={{ margin: 0 }}>
            These steps are Microsoft's and are done in your own Microsoft 365 tenant, by its administrator. Your
            organisation is the derived trunk <span className="mono">{connection.fqdn}</span>.
          </p>
          <ol className="teams-steps">
            {customerSteps(connection).map((step) => (
              <li key={step.title} className="stack-tight">
                <span className="step-name">{step.title}</span>
                <span className="muted">{step.detail}</span>
                {step.command ? <code className="mono command-line">{step.command}</code> : null}
              </li>
            ))}
          </ol>
        </div>
      </div>
    </div>
  );
}

function BindForm({
  extensions,
  lines,
  onBind,
}: {
  extensions: Extension[];
  lines: TeamsLine[];
  onBind: (extension: string, number: string) => Promise<void>;
}) {
  const [extension, setExtension] = useState("");
  const [number, setNumber] = useState("");
  const [busy, setBusy] = useState(false);
  const typed = number.trim() ? toTeamsNumber(number) : null;
  const invalid = number.trim() !== "" && typed === null;
  const bound = new Set(lines.map((line) => line.extension));

  const submit = async (event: FormEvent) => {
    event.preventDefault();
    if (!extension || !typed) return;
    setBusy(true);
    try {
      await onBind(extension, typed);
      setExtension("");
      setNumber("");
    } catch (error) {
      toastError(error);
    } finally {
      setBusy(false);
    }
  };

  return (
    <form className="stack-tight" onSubmit={submit}>
      <div className="row">
        <select
          className="select"
          style={{ maxWidth: "16rem" }}
          value={extension}
          onChange={(event) => setExtension(event.target.value)}
          aria-label="Extension"
        >
          <option value="">Extension…</option>
          {extensions.map((option) => (
            <option key={option.number} value={option.number}>
              {option.number} {option.name}
              {bound.has(option.number) ? " (replaces its Teams user)" : ""}
            </option>
          ))}
        </select>
        <input
          className={invalid ? "input mono invalid" : "input mono"}
          placeholder="+15550100"
          value={number}
          onChange={(event) => setNumber(event.target.value)}
          aria-label="The Teams user's number"
          spellCheck={false}
        />
        <button className="btn primary" type="submit" disabled={!extension || !typed || busy}>
          <Icon name="plus" size={14} strokeWidth={1.8} />
          Bind
        </button>
      </div>
      {invalid ? (
        <span className="hint">The Teams user's number in international form, + and the full number, as Teams shows it.</span>
      ) : null}
    </form>
  );
}
