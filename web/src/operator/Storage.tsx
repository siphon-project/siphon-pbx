// What the deployment stores, per organisation and per kind of data, with what each kind is kept for beside it.
// The numbers are the leader's last measurement, taken after each retention sweep, so reading this page costs
// the same on a large database as on an empty one; the time it was measured is shown with them.

import { useEffect, useState } from "react";
import { api } from "../api/client";
import type { StorageKindEntry, StorageView as StorageViewData } from "../api/types";
import { Empty, Topbar } from "../components/Page";
import { toastError } from "../components/Toasts";
import { ago } from "../format";
import { Link } from "../router";
import { dueNote, formatBytes, oldestNote, storageKindLabel, windowsNote } from "../storage";

function Rows({ kinds, now }: { kinds: StorageKindEntry[]; now: Date }) {
  return (
    <table className="table">
      <thead>
        <tr>
          <th>Kind</th>
          <th style={{ textAlign: "right" }}>Stored</th>
          <th style={{ textAlign: "right" }}>Items</th>
          <th style={{ textAlign: "right" }}>Oldest</th>
          <th>Kept for</th>
        </tr>
      </thead>
      <tbody>
        {kinds.map((entry) => {
          const due = dueNote(entry, now);
          return (
            <tr key={entry.kind}>
              <td>{storageKindLabel(entry.kind)}</td>
              <td className="mono" style={{ textAlign: "right" }}>
                {formatBytes(entry.bytes)}
              </td>
              <td className="mono" style={{ textAlign: "right" }}>
                {entry.rows.toLocaleString("en")}
              </td>
              <td className="mono" style={{ textAlign: "right" }}>
                {oldestNote(entry.oldest_at, now)}
              </td>
              <td>
                {windowsNote(entry)}
                {due ? <span className="faint">{`, ${due}`}</span> : null}
              </td>
            </tr>
          );
        })}
      </tbody>
    </table>
  );
}

/** The page's content for a measurement: its own component so it can be read without a server. */
export function StorageView({ view, now = new Date() }: { view: StorageViewData; now?: Date }) {
  if (view.measured_at === null) {
    return (
      <div className="card panel">
        <Empty title="Nothing measured yet">
          <span>The leader measures what is stored after each retention sweep, every few hours. The first figures appear then.</span>
        </Empty>
      </div>
    );
  }
  const total = view.totals.reduce((sum, entry) => sum + entry.bytes, 0);
  return (
    <>
      <span className="faint" style={{ fontSize: 12.5 }}>
        {`Measured ${ago(view.measured_at, now.getTime())}. Captured SIP is not any organisation's, so it is in the deployment's figures only.`}
      </span>
      <div className="card panel stack" style={{ maxWidth: 920 }}>
        <div className="panel-head">
          <h2>Deployment</h2>
          <span className="mono muted">{formatBytes(total)}</span>
        </div>
        <Rows kinds={view.totals} now={now} />
      </div>
      {view.organisations.map((organisation) => (
        <div key={organisation.id} className="card panel stack" style={{ maxWidth: 920 }}>
          <div className="panel-head">
            <h2>
              <Link to={`/organisations/${organisation.id}`}>{organisation.name}</Link>
            </h2>
            {organisation.held ? <span className="muted">Legal hold</span> : null}
            <span className="mono muted">{formatBytes(organisation.total_bytes)}</span>
          </div>
          <Rows kinds={organisation.kinds} now={now} />
        </div>
      ))}
    </>
  );
}

export function StoragePage() {
  const [view, setView] = useState<StorageViewData | null>(null);

  useEffect(() => {
    let active = true;
    api.operator.storage.get().then(
      (loaded) => {
        if (active) setView(loaded);
      },
      (error) => {
        if (active) toastError(error);
      },
    );
    return () => {
      active = false;
    };
  }, []);

  return (
    <>
      <Topbar title="Storage" />
      <div className="page stack">{view ? <StorageView view={view} /> : <div className="loading">Loading…</div>}</div>
    </>
  );
}
