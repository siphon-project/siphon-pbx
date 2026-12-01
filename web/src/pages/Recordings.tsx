// The organisation's recordings across calls, newest first: filtered by date and by where the audio came
// from, played and downloaded here, each linked to the call it is of.
//
// A member reads the same page and is listed the recordings of their own calls; the API decides which. An
// operator acting as the organisation is listed them and sees what each is, but is not offered the audio,
// which the API refuses them however this renders.

import { useEffect, useState } from "react";
import { api } from "../api/client";
import type { Recording, RecordingSource } from "../api/types";
import { Empty, Topbar } from "../components/Page";
import { toastError } from "../components/Toasts";
import { ago, duration } from "../format";
import { RECORDED_ELSEWHERE, callLine } from "../callLog";
import {
  NO_FILTER,
  type RecordingFilter,
  callLink,
  directionLabel,
  formatLabel,
  recordingFileName,
  recordingsQuery,
  sourceLabel,
  storage,
} from "../recordings";
import { Link } from "../router";
import { useViewing, whyUnavailable } from "../view";

export function Recordings() {
  const viewing = useViewing();
  const [filter, setFilter] = useState<RecordingFilter>(NO_FILTER);
  const [recordings, setRecordings] = useState<Recording[] | null>(null);
  const [next, setNext] = useState<string | null>(null);
  const [loadingMore, setLoadingMore] = useState(false);
  const [selected, setSelected] = useState<string | null>(null);

  useEffect(() => {
    let current = true;
    setRecordings(null);
    setNext(null);
    api.recordings.list(recordingsQuery(filter)).then(
      (page) => {
        if (!current) return;
        setRecordings(page.recordings);
        setNext(page.next);
      },
      (error) => {
        if (!current) return;
        setRecordings([]);
        toastError(error);
      },
    );
    return () => {
      current = false;
    };
  }, [filter]);

  const more = async () => {
    if (!next) return;
    setLoadingMore(true);
    try {
      const page = await api.recordings.list(recordingsQuery(filter, next));
      setRecordings((shown) => [...(shown ?? []), ...page.recordings]);
      setNext(page.next);
    } catch (error) {
      toastError(error);
    } finally {
      setLoadingMore(false);
    }
  };

  const open = recordings?.find((recording) => recording.id === selected);

  return (
    <>
      <Topbar
        title="Recordings"
        note={recordings ? `${recordings.length}${next ? "+" : ""} ${recordings.length === 1 ? "recording" : "recordings"}` : undefined}
        actions={<FilterBar filter={filter} onChange={setFilter} />}
      />
      <div className="page">
        {recordings === null ? (
          <div className="loading">Loading…</div>
        ) : recordings.length === 0 ? (
          <div className="card">
            <Empty title={filter === NO_FILTER ? "No recordings yet" : "No recordings match"}>
              <span>
                A call is recorded where its flow has a Record step. Its audio is kept here until the deployment's
                retention removes it.
              </span>
            </Empty>
          </div>
        ) : (
          <div className="split">
            <div className="stack">
              <div className="card table-card">
                <RecordingTable recordings={recordings} selected={selected} onSelect={setSelected} />
              </div>
              {next ? (
                <div className="row">
                  <button className="btn" type="button" disabled={loadingMore} onClick={() => void more()}>
                    {loadingMore ? "Loading…" : "Show older recordings"}
                  </button>
                </div>
              ) : null}
            </div>
            {open ? <RecordingDetail key={open.id} recording={open} viewing={viewing !== null} /> : null}
          </div>
        )}
      </div>
    </>
  );
}

/** The date range and the source a list is narrowed to. */
function FilterBar({ filter, onChange }: { filter: RecordingFilter; onChange: (filter: RecordingFilter) => void }) {
  return (
    <div className="row" style={{ gap: 8 }}>
      <label className="row" style={{ gap: 4 }}>
        <span className="faint">From</span>
        <input
          className="input"
          type="date"
          value={filter.from}
          onChange={(event) => onChange({ ...filter, from: event.target.value })}
          aria-label="Recorded on or after"
        />
      </label>
      <label className="row" style={{ gap: 4 }}>
        <span className="faint">To</span>
        <input
          className="input"
          type="date"
          value={filter.to}
          onChange={(event) => onChange({ ...filter, to: event.target.value })}
          aria-label="Recorded on or before"
        />
      </label>
      <select
        className="select"
        value={filter.source}
        aria-label="Where the recording came from"
        onChange={(event) => onChange({ ...filter, source: event.target.value as RecordingSource | "" })}
      >
        <option value="">Every source</option>
        <option value="own">This PBX</option>
        <option value="siprec">SIPREC</option>
      </select>
    </div>
  );
}

/** The list: when, which call, and how long. */
export function RecordingTable({
  recordings,
  selected,
  onSelect,
}: {
  recordings: Recording[];
  selected: string | null;
  onSelect: (id: string) => void;
}) {
  return (
    <table className="table">
      <thead>
        <tr>
          <th style={{ width: 100 }}>Started</th>
          <th>Call</th>
          <th style={{ width: 80 }}>Direction</th>
          <th style={{ width: 70 }}>Length</th>
        </tr>
      </thead>
      <tbody>
        {recordings.map((recording) => (
          <tr
            key={recording.id}
            className={recording.id === selected ? "clickable selected" : "clickable"}
            onClick={() => onSelect(recording.id)}
          >
            <td className="faint">{ago(recording.started_at)}</td>
            <td>
              <span className="stack-tight" style={{ gap: 2 }}>
                <span className="mono">
                  {callLine(
                    recording.call.caller_number ||
                      (recording.source === "siprec" ? RECORDED_ELSEWHERE : "unknown"),
                    recording.call.called_number,
                  )}
                </span>
                {recording.call.caller_name ? <span className="faint">{recording.call.caller_name}</span> : null}
              </span>
            </td>
            <td className="muted">{directionLabel(recording.call.direction)}</td>
            <td className="mono faint">{duration(recording.duration_ms)}</td>
          </tr>
        ))}
      </tbody>
    </table>
  );
}

/** One recording: what it is, its player and download, and the call it is of. `viewing` is an operator
 *  acting as the organisation, who is not offered the audio. */
export function RecordingDetail({ recording, viewing }: { recording: Recording; viewing: boolean }) {
  return (
    <div className="card panel stack">
      <div className="panel-head" style={{ marginBottom: 0 }}>
        <h2 style={{ fontSize: 15 }}>This recording</h2>
        <span className="pill">{sourceLabel(recording.source)}</span>
      </div>
      <dl className="review" style={{ gridTemplateColumns: "90px 1fr" }}>
        <dt>From</dt>
        <dd>
          <span className="mono">{recording.call.caller_number}</span>
          {recording.call.caller_name ? ` ${recording.call.caller_name}` : ""}
        </dd>
        <dt>To</dt>
        <dd className="mono">{recording.call.called_number}</dd>
        <dt>Direction</dt>
        <dd>{directionLabel(recording.call.direction)}</dd>
        <dt>Started</dt>
        <dd>{new Date(recording.started_at).toLocaleString(undefined, { dateStyle: "medium", timeStyle: "medium" })}</dd>
        <dt>Length</dt>
        <dd className="mono">{duration(recording.duration_ms)}</dd>
        <dt>Part</dt>
        <dd className="mono">{recording.position}</dd>
        <dt>Audio</dt>
        <dd>
          {formatLabel(recording.format, recording.channels)}
          <span className="mono faint"> {storage(recording.bytes)}</span>
        </dd>
      </dl>
      {viewing ? (
        <span className="faint">{whyUnavailable("call-content")}</span>
      ) : (
        <>
          <audio
            controls
            preload="none"
            src={api.recordings.fileUrl(recording.id)}
            style={{ width: "100%" }}
            aria-label="Recording"
          />
          <div className="row">
            <a className="link" href={api.recordings.fileUrl(recording.id)} download={recordingFileName(recording)}>
              Download
            </a>
            <Link to={callLink(recording)} className="link">
              Open the call
            </Link>
          </div>
        </>
      )}
      {viewing ? (
        <Link to={callLink(recording)} className="link">
          Open the call
        </Link>
      ) : null}
    </div>
  );
}
