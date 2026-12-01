// What the deployment stores, per organisation and per kind of data, with what each kind is kept for beside it.
// The numbers are the leader's last measurement, taken after each retention sweep, so reading this page costs
// the same on a large database as on an empty one; the time it was measured is shown with them.

import { useEffect, useState } from "react";
import { api } from "../api/client";
import type { StorageKindEntry, StorageView as StorageViewData, TranslationUsage as TranslationUsageData } from "../api/types";
import { Empty, Topbar } from "../components/Page";
import { toastError } from "../components/Toasts";
import { ago } from "../format";
import { Link } from "../router";
import { dueNote, formatBytes, oldestNote, storageKindLabel, windowsNote } from "../storage";
import { formatTranslated, monthOf } from "../translationLimits";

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

/**
 * Translated time per organisation over a calendar month, for billing: the seconds of calls that ended in it.
 * Its own component so it can be read without a server.
 */
export function TranslationUsage({
  usage,
  month,
  onMonth,
}: {
  usage: TranslationUsageData;
  month: string;
  onMonth: (month: string) => void;
}) {
  return (
    <div className="card panel stack" style={{ maxWidth: 920 }}>
      <div className="panel-head">
        <h2>Translated time</h2>
        <input
          className="input mono"
          type="month"
          value={month}
          aria-label="Month"
          onChange={(event) => event.target.value && onMonth(event.target.value)}
        />
        <span className="mono muted">{formatTranslated(usage.translated_secs)}</span>
      </div>
      <span className="faint" style={{ fontSize: 12.5 }}>
        Seconds the parties of a call were translated, counted for the calls that ended in the month (UTC), as far
        back as the call history is kept. A call still up is counted when it ends.
      </span>
      <table className="table">
        <thead>
          <tr>
            <th>Organisation</th>
            <th style={{ textAlign: "right" }}>Translated</th>
            <th style={{ textAlign: "right" }}>Seconds</th>
            <th style={{ textAlign: "right" }}>Calls</th>
          </tr>
        </thead>
        <tbody>
          {usage.organisations.map((organisation) => (
            <tr key={organisation.id}>
              <td>
                <Link to={`/organisations/${organisation.id}`}>{organisation.name}</Link>
              </td>
              <td className="mono" style={{ textAlign: "right" }}>
                {formatTranslated(organisation.translated_secs)}
              </td>
              <td className="mono" style={{ textAlign: "right" }}>
                {organisation.translated_secs.toLocaleString("en")}
              </td>
              <td className="mono" style={{ textAlign: "right" }}>
                {organisation.translated_calls.toLocaleString("en")}
              </td>
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  );
}

export function StoragePage() {
  const [view, setView] = useState<StorageViewData | null>(null);
  const [month, setMonth] = useState(() => monthOf(new Date()));

  useEffect(() => {
    let active = true;
    api.operator.storage.get(month).then(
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
  }, [month]);

  return (
    <>
      <Topbar title="Storage" />
      <div className="page stack">
        {view ? (
          <>
            <StorageView view={view} />
            <TranslationUsage usage={view.translation} month={month} onMonth={setMonth} />
          </>
        ) : (
          <div className="loading">Loading…</div>
        )}
      </div>
    </>
  );
}
