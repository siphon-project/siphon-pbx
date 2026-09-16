// The organisation's trunks: the SIP connections to carriers its calls come in and go out through.
// They are stored and checked here; siphon-sip is not configured from them yet, and the page says so.

import { type FormEvent, useCallback, useEffect, useState } from "react";
import { api } from "../api/client";
import type { Trunk, TrunkRegistration } from "../api/types";
import { Field, SwitchRow } from "../components/Fields";
import { Icon } from "../components/Icon";
import { Confirm, Modal } from "../components/Modal";
import { Empty, Topbar } from "../components/Page";
import { toast, toastError } from "../components/Toasts";
import {
  DIRECTIONS,
  MAX_REGISTRATION_INTERVAL_SECS,
  MIN_REGISTRATION_INTERVAL_SECS,
  TRANSPORTS,
  type TrunkForm,
  blankTrunkForm,
  defaultPort,
  renewedEvery,
  trunkAddress,
  trunkForm,
  trunkProblems,
  trunkSettings,
} from "../trunks";

export function Trunks() {
  const [trunks, setTrunks] = useState<Trunk[] | null>(null);
  const [registrations, setRegistrations] = useState<Map<string, TrunkRegistration>>(new Map());
  const [adding, setAdding] = useState(false);
  const [editing, setEditing] = useState<Trunk | null>(null);
  const [removing, setRemoving] = useState<Trunk | null>(null);

  const load = useCallback(() => {
    api.trunks.list().then(setTrunks, toastError);
  }, []);
  useEffect(load, [load]);

  // Outbound-registration state is live and changes on its own, so poll it (a failed poll is ignored
  // rather than toasted every time).
  useEffect(() => {
    const refresh = () =>
      api.trunks.registrations().then(
        (list) => setRegistrations(new Map(list.map((entry) => [entry.trunk_id, entry]))),
        () => {},
      );
    refresh();
    const timer = window.setInterval(refresh, 30_000);
    return () => window.clearInterval(timer);
  }, []);

  const remove = async (trunk: Trunk) => {
    try {
      await api.trunks.remove(trunk.id);
      toast(`“${trunk.name}” deleted`);
    } catch (error) {
      toastError(error);
    } finally {
      load();
    }
  };

  return (
    <>
      <Topbar
        title="Trunks"
        note={trunks ? `${trunks.length} trunks` : undefined}
        actions={
          <button className="btn primary" type="button" onClick={() => setAdding(true)}>
            <Icon name="plus" size={14} strokeWidth={1.8} />
            Add trunk
          </button>
        }
      />
      <div className="page stack">
        <div className="notice warn">
          <Icon name="warning" />
          <span>
            Registering trunks are configured into siphon-sip when it starts, so their inbound calls reach your flows. A
            trunk you add or change takes effect after siphon-sip restarts.
          </span>
        </div>
        <div className="card table-card">
          {!trunks ? (
            <div className="loading">Loading…</div>
          ) : trunks.length === 0 ? (
            <Empty title="No trunks yet">
              <span>A trunk is the connection to a carrier that calls come in and go out through.</span>
            </Empty>
          ) : (
            <table className="table">
              <thead>
                <tr>
                  <th>Name</th>
                  <th>Direction</th>
                  <th>Host</th>
                  <th>Authentication</th>
                  <th>Registers</th>
                  <th>Status</th>
                  <th>Source networks</th>
                  <th />
                </tr>
              </thead>
              <tbody>
                {trunks.map((trunk) => (
                  <tr key={trunk.id}>
                    <td style={{ fontWeight: 500 }}>{trunk.name}</td>
                    <td className="muted">{DIRECTIONS.find((entry) => entry.value === trunk.direction)?.label}</td>
                    <td>
                      <span className="mono muted">{trunkAddress(trunk)}</span>{" "}
                      <span className="faint mono" style={{ fontSize: 11.5 }}>
                        {TRANSPORTS.find((entry) => entry.value === trunk.transport)?.label}
                      </span>
                    </td>
                    <td>
                      <AuthenticationCell trunk={trunk} />
                    </td>
                    <td>
                      {trunk.registers ? (
                        <span className="muted">{renewedEvery(trunk.registration_interval_secs)}</span>
                      ) : (
                        <span className="faint">no</span>
                      )}
                    </td>
                    <td>
                      <TrunkRegistrationCell trunk={trunk} registration={registrations.get(trunk.id)} />
                    </td>
                    <td className="mono muted" title={trunk.source_networks.join("\n") || undefined}>
                      {trunk.source_networks[0] ?? <span className="faint">none</span>}
                      {trunk.source_networks.length > 1 ? <span className="faint"> +{trunk.source_networks.length - 1}</span> : null}
                    </td>
                    <td className="actions">
                      <button className="link" type="button" onClick={() => setEditing(trunk)}>
                        Edit
                      </button>
                      <button className="link danger" type="button" style={{ marginLeft: 14 }} onClick={() => setRemoving(trunk)}>
                        Delete
                      </button>
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          )}
        </div>
      </div>
      {adding ? <TrunkEditor stored={null} onSaved={load} onClose={() => setAdding(false)} /> : null}
      {editing ? <TrunkEditor key={editing.id} stored={editing} onSaved={load} onClose={() => setEditing(null)} /> : null}
      {removing ? (
        <Confirm
          title={`Delete “${removing.name}”?`}
          message="Its settings, password and source networks are removed, and cannot be brought back."
          confirm="Delete"
          onConfirm={() => void remove(removing)}
          onClose={() => setRemoving(null)}
        />
      ) : null}
    </>
  );
}

function TrunkRegistrationCell({
  trunk,
  registration,
}: {
  trunk: Trunk;
  registration: TrunkRegistration | undefined;
}) {
  if (!trunk.registers) return <span className="faint">—</span>;
  if (!registration) return <span className="faint">no report yet</span>;
  if (registration.state === "registered" && registration.expires_at && new Date(registration.expires_at) > new Date()) {
    return <span className="pill ok">registered</span>;
  }
  if (registration.state === "failed") {
    return (
      <span className="pill crit" title={registration.status_code ? `SIP ${registration.status_code}` : undefined}>
        failed{registration.failure_count > 1 ? ` ×${registration.failure_count}` : ""}
      </span>
    );
  }
  return <span className="faint">offline</span>;
}

function AuthenticationCell({ trunk }: { trunk: Trunk }) {
  if (trunk.authentication === "ip") return <span className="muted">By source address</span>;
  return (
    <span className="stack-tight" style={{ gap: 0 }}>
      <span className="row" style={{ gap: 8 }}>
        <span className="muted">Digest</span>
        {trunk.has_password ? <span className="pill ok">password set</span> : <span className="pill warn">no password</span>}
      </span>
      <span className="faint mono" style={{ fontSize: 11.5 }}>
        {trunk.username}
      </span>
    </span>
  );
}

/** Add a trunk, or change `stored`. The password is typed here and never shown back. */
function TrunkEditor({ stored, onSaved, onClose }: { stored: Trunk | null; onSaved: () => void; onClose: () => void }) {
  const [form, setForm] = useState<TrunkForm>(() => (stored ? trunkForm(stored) : blankTrunkForm()));
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const problems = trunkProblems(form, stored);
  const digest = form.authentication === "digest";
  const update = (patch: Partial<TrunkForm>) => setForm({ ...form, ...patch });

  const submit = async (event: FormEvent) => {
    event.preventDefault();
    setBusy(true);
    setError(null);
    try {
      const settings = trunkSettings(form);
      const saved = stored ? await api.trunks.update(stored.id, settings) : await api.trunks.create(settings);
      toast(stored ? `“${saved.name}” saved` : `“${saved.name}” added`);
      onSaved();
      onClose();
    } catch (failure) {
      // A network another trunk has (409), a missing master key (409) or a setting the server refuses
      // (422) is said here, and what was typed stays for another try.
      setError(failure instanceof Error ? failure.message : String(failure));
      setBusy(false);
    }
  };

  return (
    <Modal title={stored ? `Trunk “${stored.name}”` : "Add trunk"} onClose={onClose} width={580}>
      <form className="stack" onSubmit={submit}>
        <div className="grid-2">
          <Field label="Name">
            <input className="input" value={form.name} onChange={(event) => update({ name: event.target.value })} autoFocus />
          </Field>
          <Field label="Carries">
            <select
              className="select"
              value={form.direction}
              onChange={(event) => update({ direction: event.target.value as TrunkForm["direction"] })}
            >
              {DIRECTIONS.map((direction) => (
                <option key={direction.value} value={direction.value}>
                  {direction.label}
                </option>
              ))}
            </select>
          </Field>
        </div>

        <div className="stack-tight">
          <span className="section-title">Carrier</span>
          <Field label="Host" hint="The carrier's SIP server: a DNS name or an IP address.">
            <input
              className="input mono"
              value={form.host}
              onChange={(event) => update({ host: event.target.value })}
              placeholder="sip.example.com"
              spellCheck={false}
            />
          </Field>
          <div className="grid-2">
            <Field label="Transport">
              <select
                className="select"
                value={form.transport}
                onChange={(event) => update({ transport: event.target.value as TrunkForm["transport"] })}
              >
                {TRANSPORTS.map((transport) => (
                  <option key={transport.value} value={transport.value}>
                    {transport.label}
                  </option>
                ))}
              </select>
            </Field>
            <Field label="Port" hint={`${defaultPort(form.transport)} if left empty.`}>
              <input
                className="input mono"
                inputMode="numeric"
                value={form.port}
                onChange={(event) => update({ port: event.target.value })}
                placeholder={String(defaultPort(form.transport))}
              />
            </Field>
          </div>
        </div>

        <div className="stack-tight">
          <span className="section-title">Authentication</span>
          <div className="seg" role="group" aria-label="Authentication">
            <button type="button" className={digest ? undefined : "on"} aria-pressed={!digest} onClick={() => update({ authentication: "ip" })}>
              By source address
            </button>
            <button type="button" className={digest ? "on" : undefined} aria-pressed={digest} onClick={() => update({ authentication: "digest" })}>
              Username and password
            </button>
          </div>
          <span className="hint">
            {digest
              ? "Answers the carrier's challenges with a username and password (digest)."
              : "The carrier and this PBX know each other by the addresses their calls come from."}
          </span>
          {digest ? (
            <>
              <div className="grid-2" style={{ marginTop: 4 }}>
                <Field label="Username">
                  <input
                    className="input mono"
                    value={form.username}
                    onChange={(event) => update({ username: event.target.value })}
                    autoComplete="off"
                    spellCheck={false}
                  />
                </Field>
                <Field
                  label="Password"
                  hint={stored?.has_password ? "Leave empty to keep the stored password." : "Stored sealed, and never shown again."}
                >
                  <input
                    className="input"
                    type="password"
                    value={form.password}
                    onChange={(event) => update({ password: event.target.value })}
                    autoComplete="new-password"
                  />
                </Field>
              </div>
              <Field
                label={
                  <>
                    Realm <span className="faint">optional</span>
                  </>
                }
                hint="The realm to answer challenges in. Left empty, any realm the carrier challenges with."
              >
                <input
                  className="input mono"
                  value={form.realm}
                  onChange={(event) => update({ realm: event.target.value })}
                  spellCheck={false}
                />
              </Field>
              <SwitchRow
                label="Register with the carrier"
                hint="For a carrier that sends calls to wherever this PBX last registered from."
                on={form.registers}
                onChange={(on) => update({ registers: on })}
              />
              {form.registers ? (
                <Field
                  label="Renew the registration every"
                  hint={`${MIN_REGISTRATION_INTERVAL_SECS} to ${MAX_REGISTRATION_INTERVAL_SECS} seconds.`}
                >
                  <span className="row" style={{ gap: 6 }}>
                    <input
                      className="input mono"
                      style={{ width: 120 }}
                      inputMode="numeric"
                      value={form.registrationInterval}
                      onChange={(event) => update({ registrationInterval: event.target.value })}
                    />
                    <span className="faint" style={{ fontSize: 12 }}>
                      s
                    </span>
                  </span>
                </Field>
              ) : null}
            </>
          ) : null}
        </div>

        <Field
          label={
            <>
              Source networks <span className="faint">one per line</span>
            </>
          }
          hint="The addresses the carrier's calls come from: a network such as 198.51.100.0/24, or a single address. No two trunks on this system share one."
        >
          <textarea
            className="textarea mono"
            rows={3}
            value={form.sourceNetworks}
            onChange={(event) => update({ sourceNetworks: event.target.value })}
            placeholder={"198.51.100.0/24\n2001:db8::/32"}
            spellCheck={false}
          />
        </Field>

        {error ? (
          <div className="notice crit">
            <Icon name="warning" />
            <span>{error}</span>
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
            {busy ? "Saving…" : stored ? "Save" : "Add trunk"}
          </button>
        </div>
      </form>
    </Modal>
  );
}
