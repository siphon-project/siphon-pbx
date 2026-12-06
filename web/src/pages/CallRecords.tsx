// Call records: the organisation's frozen call detail records, newest first, with each one's legs and hangup
// opening under it, and an export of what is loaded as CSV.
//
// A record is made a few seconds after its call ends and never changes, so what is listed here is what a
// billing or CRM receiver is sent. The API pulls them by cursor and has no filters of its own: the list reads
// a page at a time, "Show older records" walks back, and the date and disposition controls narrow the records
// already loaded (they say so), they do not search the rest.

import { Fragment, type ReactNode, useCallback, useEffect, useState } from "react";

import { api } from "../api/client";
import type { Cdr, CdrPage } from "../api/types";
import { Empty, Topbar } from "../components/Page";
import { toastError } from "../components/Toasts";
import {
  type Narrowing,
  NO_NARROWING,
  type Pulled,
  appendOlder,
  callLogLink,
  callStillExists,
  cdrQuery,
  cdrsToCsv,
  csvFileName,
  dispositionView,
  directionLabel,
  downloadCsv,
  handledByLabel,
  hangupByLabel,
  isNarrowed,
  legLabel,
  lengthLabel,
  narrow,
  pullPages,
  reachesBack,
} from "../cdrs";
import { ago } from "../format";
import { Link } from "../router";

/** How many records one page reads. */
const PAGE = 100;

/** Read a page of the organisation's records. A module's own function, so the list does not re-read each time
 *  the page renders. */
const readOwnRecords = (query: string) => api.cdrs.list(query);

/** The organisation's call records. */
export function CallRecords() {
  return <CdrBrowser list={readOwnRecords} />;
}

/**
 * The list of records, for the organisation's page and the operator's. `list` reads a page from the route the
 * page owns; `organisation` narrows the operator's to one organisation (and re-reads when it changes);
 * `operator` adds the organisation's name to each row and takes away the link to the call log, which is the
 * organisation's.
 */
export function CdrBrowser({
  list,
  organisation,
  operator = false,
  filterBar,
}: {
  list: (query: string) => Promise<CdrPage>;
  organisation?: string;
  operator?: boolean;
  /** Controls the page puts beside the narrowing ones, such as the operator's organisation choice. */
  filterBar?: ReactNode;
}) {
  const [pulled, setPulled] = useState<Pulled | null>(null);
  const [loadingMore, setLoadingMore] = useState(false);
  const [narrowing, setNarrowing] = useState<Narrowing>(NO_NARROWING);
  const [open, setOpen] = useState<string | null>(null);
  const [reload, setReload] = useState(0);

  const read = useCallback(
    (cursor: string | null, maxPages: number, stopWhen?: (records: Cdr[]) => boolean) =>
      pullPages((next) => list(cdrQuery({ cursor: next, limit: PAGE, order: "newest", organisation })), {
        cursor,
        maxPages,
        stopWhen,
      }),
    [list, organisation],
  );

  useEffect(() => {
    let current = true;
    setPulled(null);
    setOpen(null);
    read(null, 1).then(
      (first) => {
        if (current) setPulled(first);
      },
      (error) => {
        if (!current) return;
        setPulled({ records: [], cursor: null, more: false });
        toastError(error);
      },
    );
    return () => {
      current = false;
    };
  }, [read, reload]);

  const older = async (stopWhen?: (records: Cdr[]) => boolean, maxPages = 1) => {
    if (!pulled?.more) return;
    setLoadingMore(true);
    try {
      const next = await read(pulled.cursor, maxPages, stopWhen);
      setPulled({ records: appendOlder(pulled.records, next.records), cursor: next.cursor, more: next.more });
    } catch (error) {
      toastError(error);
    } finally {
      setLoadingMore(false);
    }
  };

  const records = pulled?.records ?? [];
  const shown = narrow(records, narrowing);
  const needsOlder = pulled?.more && narrowing.from !== "" && !reachesBack(records, narrowing.from);

  return (
    <>
      <Topbar
        title="Call records"
        note={pulled ? `${records.length}${pulled.more ? "+" : ""} loaded` : undefined}
        actions={
          <div className="row" style={{ gap: 8 }}>
            <button className="btn" type="button" onClick={() => setReload((count) => count + 1)}>
              Refresh
            </button>
            <button
              className="btn"
              type="button"
              disabled={shown.length === 0}
              title="Saves the records shown below as a CSV file"
              onClick={() => downloadCsv(csvFileName(), cdrsToCsv(shown))}
            >
              Export CSV ({shown.length})
            </button>
          </div>
        }
      />
      <div className="page stack">
        <NarrowBar narrowing={narrowing} onChange={setNarrowing} extra={filterBar} loaded={records.length} />
        {pulled === null ? (
          <div className="loading">Loading…</div>
        ) : records.length === 0 ? (
          <div className="card">
            <Empty title="No call records yet">
              <span>
                A record is made a few seconds after a call ends and then never changes. It appears here once
                the first call has finished.
              </span>
            </Empty>
          </div>
        ) : (
          <>
            <div className="card table-card">
              {shown.length === 0 ? (
                <Empty title="None of the loaded records match">
                  <span>The narrowing above applies to the {records.length} records loaded so far.</span>
                </Empty>
              ) : (
                <CdrTable records={shown} open={open} onOpen={setOpen} operator={operator} />
              )}
            </div>
            <div className="row" style={{ gap: 8, alignItems: "center" }}>
              {pulled.more ? (
                <button className="btn" type="button" disabled={loadingMore} onClick={() => void older()}>
                  {loadingMore ? "Loading…" : "Show older records"}
                </button>
              ) : (
                <span className="faint">That is every record.</span>
              )}
              {needsOlder ? (
                <button
                  className="btn"
                  type="button"
                  disabled={loadingMore}
                  onClick={() => void older((got) => reachesBack(got, narrowing.from), 10)}
                >
                  Load back to {narrowing.from}
                </button>
              ) : null}
            </div>
          </>
        )}
        <span className="hint" style={{ maxWidth: 760 }}>
          Newest first, in the order the records were made. The export saves what is shown, with the columns
          documented in the call detail records page of the docs; times are UTC and durations milliseconds.
        </span>
      </div>
    </>
  );
}

/** What narrows the loaded records, labelled as doing exactly that. */
function NarrowBar({
  narrowing,
  onChange,
  extra,
  loaded,
}: {
  narrowing: Narrowing;
  onChange: (narrowing: Narrowing) => void;
  extra?: ReactNode;
  loaded: number;
}) {
  return (
    <div className="row" style={{ gap: 8, flexWrap: "wrap", alignItems: "center" }}>
      {extra}
      <label className="row" style={{ gap: 4 }}>
        <span className="faint">From</span>
        <input
          className="input"
          type="date"
          value={narrowing.from}
          onChange={(event) => onChange({ ...narrowing, from: event.target.value })}
          aria-label="Started on or after"
        />
      </label>
      <label className="row" style={{ gap: 4 }}>
        <span className="faint">To</span>
        <input
          className="input"
          type="date"
          value={narrowing.to}
          onChange={(event) => onChange({ ...narrowing, to: event.target.value })}
          aria-label="Started on or before"
        />
      </label>
      <select
        className="select"
        value={narrowing.disposition}
        aria-label="How the call ended"
        onChange={(event) => onChange({ ...narrowing, disposition: event.target.value as Narrowing["disposition"] })}
      >
        <option value="">Every outcome</option>
        <option value="answered">Answered</option>
        <option value="no_answer">No answer</option>
        <option value="busy">Busy</option>
        <option value="failed">Failed</option>
        <option value="cancelled">Cancelled</option>
      </select>
      <select
        className="select"
        value={narrowing.direction ?? ""}
        aria-label="Which way the call went"
        onChange={(event) => onChange({ ...narrowing, direction: event.target.value as Narrowing["direction"] })}
      >
        <option value="">Every direction</option>
        <option value="inbound">Inbound</option>
        <option value="outbound">Outbound</option>
        <option value="internal">Internal</option>
      </select>
      <span className="faint" style={{ fontSize: 12.5 }}>
        {isNarrowed(narrowing)
          ? `Narrows the ${loaded} records loaded so far; it does not search older ones.`
          : "Narrow the records loaded so far."}
      </span>
      {isNarrowed(narrowing) ? (
        <button className="btn" type="button" onClick={() => onChange(NO_NARROWING)}>
          Clear
        </button>
      ) : null}
    </div>
  );
}

/** The records, a row each, which opens under itself. */
export function CdrTable({
  records,
  open,
  onOpen,
  operator,
}: {
  records: Cdr[];
  open: string | null;
  onOpen: (id: string | null) => void;
  operator: boolean;
}) {
  const columns = operator ? 11 : 10;
  return (
    <table className="table">
      <thead>
        <tr>
          <th>Started</th>
          {operator ? <th>Organisation</th> : null}
          <th>Direction</th>
          <th>Caller</th>
          <th>Dialled</th>
          <th>Handled by</th>
          <th>Outcome</th>
          <th style={{ textAlign: "right" }}>Length</th>
          <th style={{ textAlign: "right" }}>Billable</th>
          <th>Trunk</th>
        </tr>
      </thead>
      <tbody>
        {records.map((cdr) => (
          <Fragment key={cdr.cdr_id}>
            <tr
              className={cdr.cdr_id === open ? "clickable selected" : "clickable"}
              onClick={() => onOpen(cdr.cdr_id === open ? null : cdr.cdr_id)}
            >
              <td className="faint" title={cdr.started_at}>
                {ago(cdr.started_at)}
              </td>
              {operator ? <td>{cdr.organisation.name}</td> : null}
              <td className="muted">{directionLabel(cdr.direction)}</td>
              <td>
                <span className="stack-tight" style={{ gap: 2 }}>
                  <span className="mono">{cdr.caller.number || "withheld"}</span>
                  {cdr.caller.name ? <span className="faint">{cdr.caller.name}</span> : null}
                </span>
              </td>
              <td className="mono">{cdr.dialled_number}</td>
              <td>{handledByLabel(cdr.handled_by)}</td>
              <td>
                <span className={`pill ${dispositionView(cdr.disposition).tone}`}>
                  {dispositionView(cdr.disposition).label}
                </span>
              </td>
              <td className="mono" style={{ textAlign: "right" }}>
                {lengthLabel(cdr.duration_ms)}
              </td>
              <td className="mono" style={{ textAlign: "right" }}>
                {lengthLabel(cdr.billable_ms)}
              </td>
              <td className="faint">{cdr.trunk ? (cdr.trunk.name ?? cdr.trunk.id) : ""}</td>
            </tr>
            {cdr.cdr_id === open ? (
              <tr>
                <td colSpan={columns}>
                  <CdrDetail cdr={cdr} operator={operator} />
                </td>
              </tr>
            ) : null}
          </Fragment>
        ))}
      </tbody>
    </table>
  );
}

/** One record in full: its times, who hung up and why, who handled it, each leg, and the call it is of. */
export function CdrDetail({ cdr, operator }: { cdr: Cdr; operator: boolean }) {
  const stamp = (iso: string | null) =>
    iso === null ? "never" : new Date(iso).toLocaleString(undefined, { dateStyle: "medium", timeStyle: "medium" });
  return (
    <div className="stack" style={{ padding: "6px 4px 10px" }}>
      <dl className="review" style={{ gridTemplateColumns: "150px 1fr" }}>
        <dt>Started</dt>
        <dd>{stamp(cdr.started_at)}</dd>
        <dt>Answered</dt>
        <dd>{stamp(cdr.answered_at)}</dd>
        <dt>Ended</dt>
        <dd>{stamp(cdr.ended_at)}</dd>
        <dt>Hung up by</dt>
        <dd>{hangupByLabel(cdr.hangup.by)}</dd>
        <dt>Ended with</dt>
        <dd className="mono">
          {cdr.hangup.sip_code ?? "no SIP code"}
          {cdr.hangup.reason ? ` ${cdr.hangup.reason}` : ""}
        </dd>
        <dt>Flow</dt>
        <dd>{cdr.flow ? `version ${cdr.flow.version}, last step ${cdr.flow.last_step ?? "none"}` : "None"}</dd>
        <dt>Recordings</dt>
        <dd>{cdr.recordings.length === 0 ? "None" : String(cdr.recordings.length)}</dd>
        <dt>Call-ID</dt>
        <dd className="mono">{cdr.sip_call_id}</dd>
        <dt>Record</dt>
        <dd className="mono">{cdr.cdr_id}</dd>
        {operator ? (
          <>
            <dt>Organisation</dt>
            <dd>
              {cdr.organisation.name}
              {cdr.organisation.external_ref ? <span className="mono faint"> {cdr.organisation.external_ref}</span> : null}
            </dd>
          </>
        ) : null}
      </dl>
      {cdr.legs.length === 0 ? (
        <span className="faint">No legs: the call never rang anyone.</span>
      ) : (
        <table className="table">
          <thead>
            <tr>
              <th>Leg</th>
              <th>From</th>
              <th>To</th>
              <th>Outcome</th>
              <th style={{ textAlign: "right" }}>Billable</th>
            </tr>
          </thead>
          <tbody>
            {cdr.legs.map((leg) => (
              <tr key={leg.position} title={legLabel(leg)}>
                <td>
                  {leg.position + 1}. {leg.kind}
                </td>
                <td className="mono">{leg.from}</td>
                <td className="mono">
                  {leg.to}
                  {leg.extension ? <span className="faint"> ext {leg.extension}</span> : null}
                </td>
                <td>
                  <span className={`pill ${dispositionView(leg.disposition).tone}`}>
                    {dispositionView(leg.disposition).label}
                  </span>
                  {leg.sip_code !== null ? <span className="mono faint"> {leg.sip_code}</span> : null}
                </td>
                <td className="mono" style={{ textAlign: "right" }}>
                  {lengthLabel(leg.billable_ms)}
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      )}
      {operator ? null : <CallLink cdr={cdr} />}
    </div>
  );
}

/** The link to the call in the call log, when the call is still there: retention removes calls, and a record
 *  outlives them. */
function CallLink({ cdr }: { cdr: Cdr }) {
  const [found, setFound] = useState<"checking" | "found" | "gone" | "unknown">("checking");

  useEffect(() => {
    let current = true;
    setFound("checking");
    api.calls.bySipCallId(cdr.sip_call_id).then(
      (calls) => {
        if (current) setFound(callStillExists(calls, cdr) ? "found" : "gone");
      },
      () => {
        if (current) setFound("unknown");
      },
    );
    return () => {
      current = false;
    };
  }, [cdr]);

  if (found === "found")
    return (
      <Link to={callLogLink(cdr)} className="link">
        Open the call
      </Link>
    );
  if (found === "gone") return <span className="faint">The call is no longer in the call log; the record is kept.</span>;
  return null;
}
