// The organisation's trunks: the SIP connections to carriers its calls come in and go out through.
// A trunk saved or deleted here is followed by siphon-sip on its own, and goes back into the shared
// directory the flow editor reads (`saveTrunk` / `removeTrunk`).

import { type FormEvent, useCallback, useEffect, useState } from "react";
import { api } from "../api/client";
import type { ExchangeSummary, OrganisationNumber, Reading, Trunk, TrunkHealth, TrunkRegistration } from "../api/types";
import { SipTrace } from "../components/Capture";
import { Field, SwitchRow } from "../components/Fields";
import { Icon } from "../components/Icon";
import { Confirm, Modal } from "../components/Modal";
import { Empty, Topbar } from "../components/Page";
import { toast, toastError } from "../components/Toasts";
import { ago, until } from "../format";
import {
  CARRIER_IDENTIFICATIONS,
  DIVERSION_HEADER_SETS,
  TRUNK_MEDIA_CHOICES,
  DIRECTIONS,
  MAX_REGISTRATION_INTERVAL_SECS,
  MIN_REGISTRATION_INTERVAL_SECS,
  TRANSPORTS,
  type TrunkForm,
  blankTrunkForm,
  callsAtOnce,
  healthByTrunk,
  healthPill,
  registrationByTrunk,
  renewedEvery,
  trunkOwners,
  trunkAddress,
  removeTrunk,
  saveTrunk,
  trunkForm,
  trunkProblems,
  trunkSettings,
} from "../trunks";
import {
  type NumberForm,
  addNumber,
  assignNumber,
  blankNumberForm,
  describeNumber,
  numberProblem,
  presentNumber,
  presentable,
  removeNumber,
} from "../numbers";
import { useAccess } from "../sections";
import { useViewing, whyReadOnly } from "../view";

export function Trunks() {
  const [trunks, setTrunks] = useState<Trunk[] | null>(null);
  const [reports, setReports] = useState<TrunkRegistration[]>([]);
  const [healthReading, setHealthReading] = useState<Reading<TrunkHealth[]> | null>(null);
  const [adding, setAdding] = useState(false);
  const [editing, setEditing] = useState<Trunk | null>(null);
  const [removing, setRemoving] = useState<Trunk | null>(null);
  const [detail, setDetail] = useState<Trunk | null>(null);
  const [numbers, setNumbers] = useState<OrganisationNumber[] | null>(null);
  const [addingNumber, setAddingNumber] = useState(false);
  const [removingNumber, setRemovingNumber] = useState<OrganisationNumber | null>(null);

  const load = useCallback(() => {
    api.trunks.list().then(setTrunks, toastError);
  }, []);
  useEffect(load, [load]);
  const loadNumbers = useCallback(() => {
    api.trunks.numbers.list().then(setNumbers, toastError);
  }, []);
  useEffect(loadNumbers, [loadNumbers]);

  // Assigning a number can take away the one a trunk presented, so both lists are read again.
  const assign = async (entry: OrganisationNumber, trunk: string | null) => {
    try {
      await assignNumber(entry.id, trunk);
    } catch (error) {
      toastError(error);
    } finally {
      load();
      loadNumbers();
    }
  };
  const present = async (trunk: Trunk, number: string | null) => {
    try {
      await presentNumber(trunk.id, number);
    } catch (error) {
      toastError(error);
    } finally {
      load();
    }
  };
  const dropNumber = async (entry: OrganisationNumber) => {
    try {
      await removeNumber(entry.id);
      toast(`${describeNumber(entry)} removed`);
    } catch (error) {
      toastError(error);
    } finally {
      load();
      loadNumbers();
    }
  };

  // Outbound-registration state is live and changes on its own, so poll it (a failed poll is ignored
  // rather than toasted every time).
  useEffect(() => {
    const poll = () => {
      api.trunks.registrations().then(
        (list) => setReports(list),
        () => {},
      );
      // siphon-sip's OPTIONS probe result, on the same beat. A poll that fails keeps the last answer.
      api.trunks.health().then(
        (reading) => setHealthReading(reading),
        () => {},
      );
    };
    poll();
    const timer = window.setInterval(poll, 30_000);
    return () => window.clearInterval(timer);
  }, []);

  // The owner's report wins, so which node registers each trunk is read off the trunks themselves.
  const registrations = registrationByTrunk(reports, trunkOwners(trunks ?? []));
  const health = healthReading ? healthByTrunk(healthReading) : new Map<string, TrunkHealth>();

  const remove = async (trunk: Trunk) => {
    try {
      await removeTrunk(trunk.id);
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
                  <th>Number to present</th>
                  <th />
                </tr>
              </thead>
              <tbody>
                {trunks.map((trunk) => (
                  <tr key={trunk.id}>
                    <td>
                      <button type="button" className="rowlink" onClick={() => setDetail(trunk)} title="SIP details">
                        <span className="rowlink-name" style={{ fontWeight: 500 }}>
                          {trunk.name}
                        </span>
                      </button>
                    </td>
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
                      <TrunkStatusCell
                        trunk={trunk}
                        registration={registrations.get(trunk.id)}
                        health={health.get(trunk.id)}
                        polled={healthReading !== null}
                      />
                    </td>
                    <td className="mono muted" title={trunk.source_networks.join("\n") || undefined}>
                      {trunk.source_networks[0] ?? <span className="faint">none</span>}
                      {trunk.source_networks.length > 1 ? <span className="faint"> +{trunk.source_networks.length - 1}</span> : null}
                    </td>
                    <td>
                      <select
                        className="select mono"
                        aria-label={`Number to present for ${trunk.name}`}
                        value={trunk.presented_number ?? ""}
                        onChange={(event) => void present(trunk, event.target.value || null)}
                      >
                        <option value="">The carrier&apos;s choice</option>
                        {presentable(numbers ?? [], trunk).map((number) => (
                          <option key={number} value={number}>
                            {number}
                          </option>
                        ))}
                        {trunk.presented_number && !presentable(numbers ?? [], trunk).includes(trunk.presented_number) ? (
                          <option value={trunk.presented_number}>{trunk.presented_number}</option>
                        ) : null}
                      </select>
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
        <NumbersCard
          trunks={trunks ?? []}
          numbers={numbers}
          onAdd={() => setAddingNumber(true)}
          onAssign={assign}
          onRemove={setRemovingNumber}
        />
      </div>
      {addingNumber ? (
        <NumberEditor
          trunks={trunks ?? []}
          onSaved={loadNumbers}
          onClose={() => setAddingNumber(false)}
        />
      ) : null}
      {removingNumber ? (
        <Confirm
          title={`Remove ${describeNumber(removingNumber)}?`}
          message="The organisation stops owning it. It is refused while a flow claims it or an extension shows it as its caller ID."
          confirm="Remove"
          onConfirm={() => void dropNumber(removingNumber)}
          onClose={() => setRemovingNumber(null)}
        />
      ) : null}
      {detail ? (
        <TrunkDetail trunk={detail} registration={registrations.get(detail.id)} onClose={() => setDetail(null)} />
      ) : null}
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

/** The numbers the organisation owns, which trunk each is assigned to, and the ones with no trunk. A flow may
 *  claim only these, and an extension's caller ID is chosen from them. */
function NumbersCard({
  trunks,
  numbers,
  onAdd,
  onAssign,
  onRemove,
}: {
  trunks: Trunk[];
  numbers: OrganisationNumber[] | null;
  onAdd: () => void;
  onAssign: (entry: OrganisationNumber, trunk: string | null) => void;
  onRemove: (entry: OrganisationNumber) => void;
}) {
  return (
    <div className="card table-card">
      <div className="panel-foot" style={{ justifyContent: "space-between", alignItems: "center" }}>
        <span className="section-title">Numbers</span>
        <button className="btn" type="button" onClick={onAdd}>
          <Icon name="plus" size={14} strokeWidth={1.8} />
          Add a number
        </button>
      </div>
      {!numbers ? (
        <div className="loading">Loading…</div>
      ) : numbers.length === 0 ? (
        <Empty title="No numbers yet">
          <span>
            The numbers the organisation owns. A flow can claim only these, an extension&apos;s caller ID is chosen
            from them, and a trunk presents one of its own.
          </span>
        </Empty>
      ) : (
        <table className="table">
          <thead>
            <tr>
              <th>Number or block</th>
              <th>Label</th>
              <th>Trunk</th>
              <th />
            </tr>
          </thead>
          <tbody>
            {numbers.map((entry) => (
              <tr key={entry.id}>
                <td className="mono">{describeNumber(entry)}</td>
                <td className="muted">{entry.label ?? <span className="faint">none</span>}</td>
                <td>
                  <select
                    className="select"
                    aria-label={`Trunk for ${describeNumber(entry)}`}
                    value={entry.trunk ?? ""}
                    onChange={(event) => onAssign(entry, event.target.value || null)}
                  >
                    <option value="">Not assigned</option>
                    {trunks.map((trunk) => (
                      <option key={trunk.id} value={trunk.id}>
                        {trunk.name}
                      </option>
                    ))}
                  </select>
                </td>
                <td className="actions">
                  <button className="link danger" type="button" onClick={() => onRemove(entry)}>
                    Remove
                  </button>
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      )}
    </div>
  );
}

/** Add a number, or a block of consecutive numbers. */
function NumberEditor({ trunks, onSaved, onClose }: { trunks: Trunk[]; onSaved: () => void; onClose: () => void }) {
  const [form, setForm] = useState<NumberForm>(() => blankNumberForm(trunks.length === 1 ? (trunks[0]?.id ?? "") : ""));
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const problem = form.from.trim() === "" ? null : numberProblem(form);
  const update = (patch: Partial<NumberForm>) => setForm({ ...form, ...patch });
  const submit = async (event: FormEvent) => {
    event.preventDefault();
    setBusy(true);
    setError(null);
    try {
      const added = await addNumber(form);
      toast(`${describeNumber(added)} added`);
      onSaved();
      onClose();
    } catch (failure) {
      setError(failure instanceof Error ? failure.message : String(failure));
      setBusy(false);
    }
  };
  return (
    <Modal title="Add a number" onClose={onClose} width={480}>
      <form className="stack" onSubmit={submit}>
        <div className="grid-2">
          <Field label="Number or first number">
            <input
              className="input mono"
              value={form.from}
              onChange={(event) => update({ from: event.target.value })}
              placeholder="+15550100"
              spellCheck={false}
              autoFocus
            />
          </Field>
          <Field label="Last number" hint="Only for a block. Both ends are included.">
            <input
              className="input mono"
              value={form.to}
              onChange={(event) => update({ to: event.target.value })}
              placeholder="+15550149"
              spellCheck={false}
            />
          </Field>
        </div>
        <div className="grid-2">
          <Field label="Label">
            <input className="input" value={form.label} onChange={(event) => update({ label: event.target.value })} />
          </Field>
          <Field label="Trunk">
            <select className="select" value={form.trunk} onChange={(event) => update({ trunk: event.target.value })}>
              <option value="">Not assigned</option>
              {trunks.map((trunk) => (
                <option key={trunk.id} value={trunk.id}>
                  {trunk.name}
                </option>
              ))}
            </select>
          </Field>
        </div>
        {error ? (
          <div className="notice crit">
            <Icon name="warning" />
            <span>{error}</span>
          </div>
        ) : null}
        <div className="panel-foot" style={{ marginTop: 4, alignItems: "center" }}>
          <span className="faint" style={{ marginRight: "auto", fontSize: 12.5 }}>
            {problem ?? ""}
          </span>
          <button className="btn" type="button" onClick={onClose}>
            Cancel
          </button>
          <button className="btn primary" type="submit" disabled={busy || form.from.trim() === "" || problem !== null}>
            {busy ? "Adding…" : "Add"}
          </button>
        </div>
      </form>
    </Modal>
  );
}

/** The SIP layer behind one trunk: how it connects, how it authenticates, and its outbound registration. */
function TrunkDetail({
  trunk,
  registration,
  onClose,
}: {
  trunk: Trunk;
  registration: TrunkRegistration | undefined;
  onClose: () => void;
}) {
  // The capture is an administrator's: no section grants it.
  const mayReadCapture = useAccess().administrator;
  const transport = TRANSPORTS.find((entry) => entry.value === trunk.transport)?.label ?? trunk.transport;
  const direction = DIRECTIONS.find((entry) => entry.value === trunk.direction)?.label ?? trunk.direction;
  return (
    <Modal title={`Trunk “${trunk.name}”`} onClose={onClose} width={560}>
      <div className="stack">
        <div className="row" style={{ gap: 12, alignItems: "center" }}>
          <span className="stack-tight" style={{ gap: 2 }}>
            <span style={{ fontWeight: 600 }}>{trunk.name}</span>
            <span className="faint">{direction}</span>
          </span>
          {trunk.registers ? (
            <span style={{ marginLeft: "auto" }}>
              <TrunkRegistrationCell trunk={trunk} registration={registration} />
            </span>
          ) : null}
        </div>

        <div className="stack-tight">
          <span className="section-title">Connection</span>
          <dl className="review">
            <dt>Carrier</dt>
            <dd className="mono">{trunkAddress(trunk)}</dd>
            <dt>Transport</dt>
            <dd className="mono">{transport}</dd>
            {trunk.proxy ? (
              <>
                <dt>Outbound proxy</dt>
                <dd className="mono">{trunk.proxy}</dd>
              </>
            ) : null}
            <dt>Forwarded calls say so with</dt>
            <dd>{DIVERSION_HEADER_SETS.find((entry) => entry.value === trunk.diversion_headers)?.label}</dd>
            <dt>Media</dt>
            <dd>{TRUNK_MEDIA_CHOICES.find((entry) => entry.value === trunk.media)?.label}</dd>
          </dl>
        </div>

        <div className="stack-tight">
          <span className="section-title">Call limits</span>
          <dl className="review">
            <dt>Calls at once</dt>
            <dd className="mono">{callsAtOnce(trunk)}</dd>
            <dt>New calls a second</dt>
            <dd className="mono">{trunk.max_calls_per_second ?? "no limit"}</dd>
          </dl>
        </div>

        <div className="stack-tight">
          <span className="section-title">Authentication</span>
          {trunk.authentication === "digest" ? (
            <dl className="review">
              <dt>Method</dt>
              <dd>Digest</dd>
              <dt>Username</dt>
              <dd className="mono">{trunk.username}</dd>
              {trunk.registration_user ? (
                <>
                  <dt>Registration number</dt>
                  <dd className="mono">{trunk.registration_user}</dd>
                </>
              ) : null}
              {trunk.realm ? (
                <>
                  <dt>Realm</dt>
                  <dd className="mono">{trunk.realm}</dd>
                </>
              ) : null}
              <dt>Password</dt>
              <dd>{trunk.has_password ? <span className="pill ok">set</span> : <span className="pill warn">none</span>}</dd>
              <dt>Recognises us by</dt>
              <dd>
                {CARRIER_IDENTIFICATIONS.find((entry) => entry.value === trunk.carrier_identifies_us_by)?.label}
              </dd>
            </dl>
          ) : (
            <div className="notice">
              <span>
                By source address — the carrier and this PBX know each other by the networks their calls come
                from, not a username and password.
              </span>
            </div>
          )}
        </div>

        {trunk.registers ? (
          <div className="stack-tight">
            <span className="section-title">Outbound registration</span>
            <dl className="review">
              <dt>Address of record</dt>
              <dd className="mono">
                sip:{trunk.registration_user ?? trunk.username}@{trunk.host}
              </dd>
              <dt>Renews</dt>
              <dd>{renewedEvery(trunk.registration_interval_secs)}</dd>
              <dt>Registered from</dt>
              <dd>
                {trunk.owner_node ? (
                  <>
                    node <span className="mono">{trunk.owner_node}</span>
                    {trunk.handoff_node ? (
                      <span className="faint">
                        {" "}
                        (moving to <span className="mono">{trunk.handoff_node}</span>)
                      </span>
                    ) : null}
                  </>
                ) : (
                  <span className="faint">no node has taken it yet</span>
                )}
              </dd>
              {trunk.preferred_node ? (
                <>
                  <dt>Preferred node</dt>
                  <dd className="mono">{trunk.preferred_node}</dd>
                </>
              ) : null}
              {trunk.outbound_via_owner ? (
                <>
                  <dt>Calls out</dt>
                  <dd>leave from the node that registers this trunk</dd>
                </>
              ) : null}
              {registration?.expires_at ? (
                <>
                  <dt>Expires</dt>
                  <dd>{until(registration.expires_at)}</dd>
                </>
              ) : null}
              {registration?.state === "failed" && registration.status_code ? (
                <>
                  <dt>Last failure</dt>
                  <dd className="mono">
                    SIP {registration.status_code}
                    {registration.failure_count > 1 ? ` (×${registration.failure_count})` : ""}
                  </dd>
                </>
              ) : null}
              {registration ? (
                <>
                  <dt>Reported</dt>
                  <dd className="faint">
                    {ago(registration.updated_at)} by node <span className="mono">{registration.node}</span>
                  </dd>
                </>
              ) : (
                <>
                  <dt>State</dt>
                  <dd className="faint">no report yet</dd>
                </>
              )}
            </dl>
          </div>
        ) : null}

        <div className="stack-tight">
          <span className="section-title">Source networks</span>
          {trunk.source_networks.length ? (
            <span className="row" style={{ gap: 10, flexWrap: "wrap" }}>
              {trunk.source_networks.map((network) => (
                <span key={network} className="mono" style={{ fontSize: 12.5 }}>
                  {network}
                </span>
              ))}
            </span>
          ) : (
            <span className="faint">None set.</span>
          )}
        </div>

        {mayReadCapture ? (
          <div className="stack-tight">
            <span className="section-title">Recent SIP</span>
            <span className="hint">
              What named this carrier: its own registration and the calls that crossed it. Keepalives are not kept
              — a ping that was answered says only that the carrier is up, which the status above reports. A
              carrier known only by a DNS name is recognised here by the networks declared above, so declaring
              them is what fills this in for an inbound call.
            </span>
            <TrunkTrace id={trunk.id} />
          </div>
        ) : null}

        <div className="row" style={{ gap: 8, alignItems: "baseline" }}>
          <span className="faint" style={{ fontSize: 12.5 }}>
            Contact user
          </span>
          <span className="mono faint" style={{ fontSize: 12.5 }}>
            {trunk.contact_user}
          </span>
        </div>
      </div>
    </Modal>
  );
}

/** One trunk's recent SIP, read from the capture. */
function TrunkTrace({ id }: { id: string }) {
  const [exchanges, setExchanges] = useState<ExchangeSummary[] | null>(null);

  useEffect(() => {
    setExchanges(null);
    api.captures.trunk(id, 24 * 7, 20).then(setExchanges, toastError);
  }, [id]);

  return (
    <SipTrace exchanges={exchanges} pcapUrl={api.captures.pcapUrl} empty="Nothing in the last week named this trunk." />
  );
}

/** The registration pill for a registering trunk and, beside it, the carrier's health for one that places
 *  calls. A trunk with neither shows a dash. */
function TrunkStatusCell({
  trunk,
  registration,
  health,
  polled,
}: {
  trunk: Trunk;
  registration: TrunkRegistration | undefined;
  health: TrunkHealth | undefined;
  polled: boolean;
}) {
  const pill = healthPill(trunk.direction, health, polled);
  if (!pill) return <TrunkRegistrationCell trunk={trunk} registration={registration} />;
  return (
    <span className="row" style={{ gap: 6, flexWrap: "wrap" }}>
      {trunk.registers ? <TrunkRegistrationCell trunk={trunk} registration={registration} /> : null}
      <span className={`pill ${pill.tone}`}>{pill.label}</span>
    </span>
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
  const readOnly = whyReadOnly(useViewing(), stored?.has_password ?? false);
  const digest = form.authentication === "digest";
  const update = (patch: Partial<TrunkForm>) => setForm({ ...form, ...patch });

  const submit = async (event: FormEvent) => {
    event.preventDefault();
    setBusy(true);
    setError(null);
    try {
      const settings = trunkSettings(form);
      const saved = await saveTrunk(stored, settings);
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
        {readOnly ? (
          <div className="notice warn">
            <Icon name="warning" />
            <span>{readOnly}</span>
          </div>
        ) : null}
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
            <Field label="Port" hint="Blank: found by DNS (SRV), then 5060/5061.">
              <input
                className="input mono"
                inputMode="numeric"
                value={form.port}
                onChange={(event) => update({ port: event.target.value })}
                placeholder="SRV"
              />
            </Field>
          </div>
          <Field
            label="Outbound proxy"
            hint="Optional. Every request goes here while the host above stays the account domain. Found by A/AAAA, not SRV: give a port unless it is 5060 (5061 for TLS)."
          >
            <input
              className="input mono"
              value={form.proxy}
              onChange={(event) => update({ proxy: event.target.value })}
              placeholder="sip:sbc.example.com:5060;transport=udp"
              spellCheck={false}
            />
          </Field>
        </div>

        <div className="stack-tight">
          <span className="section-title">Call limits</span>
          <div className="grid-2">
            <Field
              label="Calls at once"
              hint="Calls in and out together, across every node. A call in past it is refused (503); a call out takes the next trunk. Blank: no limit."
            >
              <input
                className="input mono"
                inputMode="numeric"
                value={form.maxConcurrentCalls}
                onChange={(event) => update({ maxConcurrentCalls: event.target.value })}
                placeholder="No limit"
              />
            </Field>
            <Field label="New calls a second" hint="Calls in and out together. Blank: no limit.">
              <input
                className="input mono"
                inputMode="numeric"
                value={form.maxCallsPerSecond}
                onChange={(event) => update({ maxCallsPerSecond: event.target.value })}
                placeholder="No limit"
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
                    Registration number <span className="faint">optional</span>
                  </>
                }
                hint="The number the carrier registers this trunk as, when it differs from the username."
              >
                <input
                  className="input mono"
                  value={form.registrationUser}
                  onChange={(event) => update({ registrationUser: event.target.value })}
                  placeholder="+15550123"
                  autoComplete="off"
                  spellCheck={false}
                />
              </Field>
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
              <Field
                label="The carrier recognises us by"
                hint={CARRIER_IDENTIFICATIONS.find((entry) => entry.value === form.carrierIdentifiesUsBy)?.hint}
              >
                <select
                  className="select"
                  value={form.carrierIdentifiesUsBy}
                  onChange={(event) =>
                    update({ carrierIdentifiesUsBy: event.target.value as TrunkForm["carrierIdentifiesUsBy"] })
                  }
                >
                  {CARRIER_IDENTIFICATIONS.map((identification) => (
                    <option key={identification.value} value={identification.value}>
                      {identification.label}
                    </option>
                  ))}
                </select>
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
              {form.registers ? (
                <Field
                  label="Preferred node"
                  hint="Where siphon-pbx runs as several nodes on one database: the node to register from whenever it runs. Blank lets any node take it."
                >
                  <input
                    className="input mono"
                    style={{ width: 240 }}
                    value={form.preferredNode}
                    onChange={(event) => update({ preferredNode: event.target.value })}
                  />
                </Field>
              ) : null}
              {form.registers ? (
                <SwitchRow
                  label="Calls out leave from the node that registers this trunk"
                  hint="For a carrier that accepts calls only from the address that registered. Where siphon-pbx runs as several nodes, the other nodes send their calls out through that node."
                  on={form.outboundViaOwner}
                  onChange={(on) => update({ outboundViaOwner: on })}
                />
              ) : null}
            </>
          ) : null}
        </div>

        <Field
          label="A forwarded call says so with"
          hint={DIVERSION_HEADER_SETS.find((entry) => entry.value === form.diversionHeaders)?.hint}
        >
          <select
            className="select"
            value={form.diversionHeaders}
            onChange={(event) =>
              update({ diversionHeaders: event.target.value as TrunkForm["diversionHeaders"] })
            }
          >
            {DIVERSION_HEADER_SETS.map((entry) => (
              <option key={entry.value} value={entry.value}>
                {entry.label}
              </option>
            ))}
          </select>
        </Field>

        <Field
          label="The carrier takes its media as"
          hint={TRUNK_MEDIA_CHOICES.find((entry) => entry.value === form.media)?.hint}
        >
          <select
            className="select"
            value={form.media}
            onChange={(event) => update({ media: event.target.value as TrunkForm["media"] })}
          >
            {TRUNK_MEDIA_CHOICES.map((entry) => (
              <option key={entry.value} value={entry.value}>
                {entry.label}
              </option>
            ))}
          </select>
        </Field>

        {form.direction !== "inbound" ? (
          <SwitchRow
            label="Carries extension numbers"
            hint="Send numbers shaped like extensions that no extension here answers out over this trunk, for linking to another phone system."
            on={form.carriesExtensions}
            onChange={(on) => update({ carriesExtensions: on })}
          />
        ) : null}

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
          <button
            className="btn primary"
            type="submit"
            disabled={busy || problems.length > 0 || readOnly !== null}
            title={readOnly ?? undefined}
          >
            {busy ? "Saving…" : stored ? "Save" : "Add trunk"}
          </button>
        </div>
      </form>
    </Modal>
  );
}
