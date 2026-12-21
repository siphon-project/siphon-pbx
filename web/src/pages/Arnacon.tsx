// Arnacon: which of the organisation's extensions an app identity calls as.
//
// The sponsor's phone app calls over HTTPS and a data channel instead of SIP. The administrator binds each
// app identity to one of the organisation's extensions; an identity is one extension's across the whole
// deployment, so one another organisation holds is refused. Ringing a bound extension rings its app beside its
// phones; calls from the app are not routed yet, and the page says so rather than reading as finished.

import { type FormEvent, useEffect, useState } from "react";
import { api } from "../api/client";
import type { ArnaconConnection, ArnaconLine, Extension } from "../api/types";
import { arnaconAddress, toArnaconIdentity } from "../arnacon";
import { Icon } from "../components/Icon";
import { Topbar } from "../components/Page";
import { toast, toastError } from "../components/Toasts";
import { useDirectory } from "../directory";

export function Arnacon() {
  const directory = useDirectory();
  const [connection, setConnection] = useState<ArnaconConnection | null>(null);

  useEffect(() => {
    api.arnacon.get().then(setConnection, toastError);
  }, []);

  const bind = async (extension: string, identity: string) => {
    const bound = await api.arnacon.bind(extension, identity);
    setConnection((current) =>
      current
        ? {
            ...current,
            lines: [...current.lines.filter((line) => line.extension !== bound.extension), bound].sort(byExtension),
          }
        : current,
    );
    toast(`Extension ${bound.extension} is bound to ${bound.identity}`);
  };

  const unbind = async (line: ArnaconLine) => {
    try {
      await api.arnacon.unbind(line.extension);
      setConnection((current) =>
        current ? { ...current, lines: current.lines.filter((kept) => kept.extension !== line.extension) } : current,
      );
      toast(`Extension ${line.extension} is no longer bound to an app identity`);
    } catch (error) {
      toastError(error);
    }
  };

  return (
    <>
      <Topbar title="Arnacon" note={connection?.domain ?? undefined} />
      <div className="page stack">
        {connection ? (
          <ArnaconView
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

function byExtension(left: ArnaconLine, right: ArnaconLine): number {
  return left.extension.length - right.extension.length || left.extension.localeCompare(right.extension);
}

/** The page once the connection is known. */
export function ArnaconView({
  connection,
  extensions,
  onBind,
  onUnbind,
}: {
  connection: ArnaconConnection;
  extensions: Extension[];
  onBind: (extension: string, identity: string) => Promise<void>;
  onUnbind: (line: ArnaconLine) => void;
}) {
  if (!connection.enabled) {
    return (
      <div className="card panel">
        <div className="notice">
          <Icon name="warning" />
          <span>
            This PBX is not set up for Arnacon. Your operator names the app listener's domain; ask them if you need it.
          </span>
        </div>
      </div>
    );
  }
  const names = new Map(extensions.map((extension) => [extension.number, extension.name]));
  return (
    <div className="stack">
      <div className="card panel">
        <div className="notice">
          <Icon name="warning" />
          <span>
            Ringing a bound extension rings its app beside its phones, and the first to answer takes the call.
            Calls from the app are not routed yet.
          </span>
        </div>
      </div>
      <div className="card panel stack">
        <div className="panel-head">
          <h2>App identities</h2>
        </div>
        <p className="muted" style={{ margin: 0 }}>
          An extension bound to an app identity is that identity's: a call the app places will leave as the
          extension's, and ringing the extension will ring the app. An identity is one extension's across the whole
          PBX.
        </p>
        {connection.lines.length ? (
          <div className="stack-tight">
            {connection.lines.map((line) => (
              <div key={line.extension} className="list-row">
                <Icon name="mobile" size={15} />
                <span className="mono">{line.extension}</span>
                <span>{names.get(line.extension) ?? ""}</span>
                <span className="mono muted" title={arnaconAddress(line.identity, connection.domain) ?? undefined}>
                  {line.identity}
                </span>
                <button className="link danger" type="button" style={{ marginLeft: "auto" }} onClick={() => onUnbind(line)}>
                  Unbind
                </button>
              </div>
            ))}
          </div>
        ) : (
          <span className="muted">No extension is bound to an app identity yet.</span>
        )}
        <BindForm extensions={extensions} lines={connection.lines} onBind={onBind} />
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
  lines: ArnaconLine[];
  onBind: (extension: string, identity: string) => Promise<void>;
}) {
  const [extension, setExtension] = useState("");
  const [identity, setIdentity] = useState("");
  const [busy, setBusy] = useState(false);
  const typed = identity.trim() ? toArnaconIdentity(identity) : null;
  const invalid = identity.trim() !== "" && typed === null;
  const bound = new Set(lines.map((line) => line.extension));

  const submit = async (event: FormEvent) => {
    event.preventDefault();
    if (!extension || !typed) return;
    setBusy(true);
    try {
      await onBind(extension, typed);
      setExtension("");
      setIdentity("");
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
              {bound.has(option.number) ? " (replaces its app identity)" : ""}
            </option>
          ))}
        </select>
        <input
          className={invalid ? "input mono invalid" : "input mono"}
          placeholder="alice.example.global"
          value={identity}
          onChange={(event) => setIdentity(event.target.value)}
          aria-label="The app identity"
          spellCheck={false}
        />
        <button className="btn primary" type="submit" disabled={!extension || !typed || busy}>
          <Icon name="plus" size={14} strokeWidth={1.8} />
          Bind
        </button>
      </div>
      {invalid ? (
        <span className="hint">
          A name such as alice.example.global (at least three labels, the last one global), or a DID of digits only, at
          most 21.
        </span>
      ) : null}
    </form>
  );
}
