// Every organisation on this siphon-pbx: where it opens, and how far it is set up.

import { type FormEvent, useEffect, useState } from "react";
import { api } from "../api/client";
import type { OrganisationRecord } from "../api/types";
import { Field } from "../components/Fields";
import { Icon } from "../components/Icon";
import { Modal } from "../components/Modal";
import { Empty, Topbar } from "../components/Page";
import { toast, toastError } from "../components/Toasts";
import { Link, navigate } from "../router";
import { browserZone, timeZones } from "../timezones";

/** The one thing to know about an organisation at a glance: what, if anything, it is waiting for. */
function progress(organisation: OrganisationRecord): { className: string; label: string } {
  if (organisation.hostnames.length === 0) return { className: "pill warn", label: "No hostname" };
  if (organisation.has_administrator) return { className: "pill ok", label: "Set up" };
  if (organisation.open_invite) return { className: "pill live", label: "Invited" };
  return { className: "pill idle", label: "Not invited" };
}

export function Organisations() {
  const [organisations, setOrganisations] = useState<OrganisationRecord[] | null>(null);
  const [adding, setAdding] = useState(false);

  useEffect(() => {
    let active = true;
    api.operator.organisations.list().then((loaded) => {
      if (active) setOrganisations(loaded);
    }, toastError);
    return () => {
      active = false;
    };
  }, []);

  return (
    <>
      <Topbar
        title="Organisations"
        note={organisations ? `${organisations.length} on this siphon-pbx` : undefined}
        actions={
          <button className="btn primary" type="button" onClick={() => setAdding(true)}>
            <Icon name="plus" size={14} strokeWidth={1.8} />
            Add organisation
          </button>
        }
      />
      <div className="page">
        <div className="card" style={{ overflow: "hidden" }}>
          {!organisations ? (
            <div className="loading">Loading…</div>
          ) : organisations.length === 0 ? (
            <Empty title="No organisations yet">
              <span>Each organisation has its own flows, extensions and calls, and opens at its own hostname.</span>
            </Empty>
          ) : (
            <table className="table">
              <thead>
                <tr>
                  <th>Organisation</th>
                  <th>Hostnames</th>
                  <th style={{ width: 140 }}>State</th>
                </tr>
              </thead>
              <tbody>
                {organisations.map((organisation) => {
                  const state = progress(organisation);
                  const [first, ...more] = organisation.hostnames;
                  const to = `/organisations/${organisation.id}`;
                  return (
                    <tr key={organisation.id} className="clickable" onClick={() => navigate(to)}>
                      <td>
                        <span className="stack-tight" style={{ gap: 0 }}>
                          <Link to={to} className="">
                            <span style={{ fontWeight: 500, color: "var(--text)" }}>{organisation.name}</span>
                          </Link>
                          <span className="faint" style={{ fontSize: 12 }}>
                            {organisation.time_zone}
                          </span>
                        </span>
                      </td>
                      <td className="mono muted">
                        {first ?? <span className="faint">none</span>}
                        {more.length ? <span className="faint"> +{more.length}</span> : null}
                      </td>
                      <td>
                        <span className={state.className}>{state.label}</span>
                      </td>
                    </tr>
                  );
                })}
              </tbody>
            </table>
          )}
        </div>
      </div>
      {adding ? <AddOrganisation onClose={() => setAdding(false)} /> : null}
    </>
  );
}

function AddOrganisation({ onClose }: { onClose: () => void }) {
  const [organisation, setOrganisation] = useState({ name: "", time_zone: browserZone() });
  const [busy, setBusy] = useState(false);

  const submit = async (event: FormEvent) => {
    event.preventDefault();
    setBusy(true);
    try {
      const created = await api.operator.organisations.create({
        name: organisation.name.trim(),
        time_zone: organisation.time_zone,
      });
      toast(`${created.name} created`);
      navigate(`/organisations/${created.id}`);
    } catch (error) {
      toastError(error);
      setBusy(false);
    }
  };

  return (
    <Modal title="Add organisation" onClose={onClose}>
      <form className="stack" onSubmit={submit}>
        <Field label="Name" hint="Its administrator can rename it during setup.">
          <input className="input" value={organisation.name} onChange={(event) => setOrganisation({ ...organisation, name: event.target.value })} autoFocus />
        </Field>
        <Field label="Time zone">
          <select className="select" value={organisation.time_zone} onChange={(event) => setOrganisation({ ...organisation, time_zone: event.target.value })}>
            {timeZones(organisation.time_zone).map((zone) => (
              <option key={zone} value={zone}>
                {zone}
              </option>
            ))}
          </select>
        </Field>
        <div className="panel-foot" style={{ marginTop: 4 }}>
          <button className="btn" type="button" onClick={onClose}>
            Cancel
          </button>
          <button className="btn primary" type="submit" disabled={busy || !organisation.name.trim()}>
            Add organisation
          </button>
        </div>
      </form>
    </Modal>
  );
}
