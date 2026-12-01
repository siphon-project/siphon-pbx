// The organisation's call log: every call its flows took, newest first. A call opens on the path it
// took through its flow, block by block, and on its legs, each with what the capture kept of it.
//
// A member reads the same page in its own mode: their own calls only (the API filters them), each marked
// when they missed it, and a call opens on what was said when the API says that was theirs to read. The
// path and the captures are an administrator's, so a member's page does not ask for them.

import { Fragment, useEffect, useState } from "react";
import { ApiError, api } from "../api/client";
import type {
  CallHolder,
  CallRecord,
  CallRecordingPart,
  CallTranscript,
  ExchangeView,
} from "../api/types";
import {
  type Leg,
  callFacts,
  callLegs,
  callLength,
  callPath,
  flowVersionKey,
  legOutcome,
  missedByThem,
  outcomeSentence,
  outcomeView,
  callLine,
  placedBy,
  stepLabel,
} from "../callLog";
import { CallQuality, Ladder, PcapLink } from "../components/Capture";
import { Icon } from "../components/Icon";
import { Empty, Topbar, WindowPicker } from "../components/Page";
import { Confirm } from "../components/Modal";
import { toast, toastError } from "../components/Toasts";
import { type Directory, extensionName, useDirectory } from "../directory";
import type { Flow } from "../flow/model";
import { ago, duration, offset } from "../format";
import { holdControl } from "../callHold";
import { callPartFileName } from "../recordings";
import { navigate, useLocation } from "../router";
import { CallTabs } from "./LiveCalls";
import { useViewing, whyUnavailable } from "../view";

/** How many calls a window lists at most; the API allows up to 500. */
const LIMIT = 200;

/** The call log. `member` is a member's own: their calls, no flow column, no path and no captures. */
export function Calls({ member = false }: { member?: boolean }) {
  const [hours, setHours] = useState(24);
  const [calls, setCalls] = useState<CallRecord[] | null>(null);
  const [selected, setSelected] = useState<string | null>(null);
  // Opened on one call (from a recording): `call_id` is its SIP Call-ID, `open` its own id, since a caller
  // who redials can reuse a Call-ID. Read by Call-ID rather than from the window, which may not reach it.
  const { query } = useLocation();
  const linkedCall = query.get("call_id");
  const linkedOpen = query.get("open");

  useEffect(() => {
    setCalls(null);
    if (linkedCall) {
      api.calls.bySipCallId(linkedCall).then((found) => {
        setCalls(found);
        setSelected(found.find((call) => call.id === linkedOpen)?.id ?? found[0]?.id ?? null);
      }, toastError);
      return;
    }
    api.calls.list(hours, LIMIT).then(setCalls, toastError);
  }, [hours, linkedCall, linkedOpen]);

  const open = calls?.find((call) => call.id === selected);
  const heldBy = (id: string, holder: CallHolder | null) =>
    setCalls((current) => current && current.map((call) => (call.id === id ? { ...call, legal_hold: holder } : call)));

  return (
    <>
      <Topbar
        title="Calls"
        note={calls ? `${calls.length} ${calls.length === 1 ? "call" : "calls"}` : undefined}
        actions={
          <>
            <CallTabs on="log" />
            <WindowPicker
              hours={hours}
              onChange={(chosen) => {
                // A window is a list of calls again, not the one call a recording linked to.
                if (linkedCall) navigate("/calls");
                setHours(chosen);
              }}
            />
          </>
        }
      />
      <div className="page">
        {calls === null ? (
          <div className="loading">Loading…</div>
        ) : calls.length === 0 ? (
          <div className="card">
            {member ? (
              <Empty title="No calls for you in this window">
                <span>
                  The calls your extensions placed or were rung by, and the ones that ended in a mailbox you read, show
                  here.
                </span>
              </Empty>
            ) : (
              <Empty title="No calls yet">
                <span>
                  Every call a flow of this organisation takes is kept here, with the path it took through the flow and
                  what was said on the wire.
                </span>
              </Empty>
            )}
          </div>
        ) : (
          <div className="split">
            <div className="card table-card">
              <table className="table">
                <thead>
                  <tr>
                    <th style={{ width: 100 }}>Started</th>
                    <th>Call</th>
                    {member ? null : <th>Flow</th>}
                    <th style={{ width: 130 }}>Outcome</th>
                    <th style={{ width: 60 }}>Code</th>
                    <th style={{ width: 70 }}>Length</th>
                  </tr>
                </thead>
                <tbody>
                  {calls.map((call) => (
                    <tr
                      key={call.id}
                      className={call.id === selected ? "clickable selected" : "clickable"}
                      onClick={() => setSelected(call.id)}
                    >
                      <td className="faint">{ago(call.started_at)}</td>
                      <td>
                        <span className="stack-tight" style={{ gap: 2 }}>
                          <span className="mono">
                            {callLine(placedBy(call), call.dialled_number)}
                          </span>
                          {call.caller_name ? <span className="faint">{call.caller_name}</span> : null}
                        </span>
                      </td>
                      {member ? null : (
                        <td>
                          <FlowName call={call} />
                        </td>
                      )}
                      <td>
                        <OutcomePill call={call} />
                        {call.legal_hold ? (
                          <span className="pill" style={{ marginLeft: 6 }}>
                            held
                          </span>
                        ) : null}
                      </td>
                      <td className="mono muted">{call.final_code ?? <span className="faint">none</span>}</td>
                      <td className="mono faint">{duration(callLength(call))}</td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
            {open ? <CallDetail key={open.id} call={open} member={member} onHold={heldBy} /> : null}
          </div>
        )}
      </div>
    </>
  );
}

/** How the call ended; for a member, first of all whether it was one they missed. */
function OutcomePill({ call }: { call: CallRecord }) {
  if (missedByThem(call)) return <span className="pill warn">missed</span>;
  const view = outcomeView(call.outcome);
  return <span className={`pill ${view.tone}`}>{view.label}</span>;
}

/** The flow under the name it has now, and the version the call entered. */
function FlowName({ call }: { call: CallRecord }) {
  // A recording session another PBX sent ran no flow here.
  if (call.origin === "siprec") return <span className="faint">none</span>;
  // A version-0 call with no flow entered no stored flow: it is an internal call to an extension,
  // rung directly by an auto-generated flow (which is not stored, so it has no name or version).
  if (call.flow_id === null && call.flow_version === 0) {
    return <span className="faint">Direct to extension</span>;
  }
  return (
    <span>
      {call.flow_name ?? <span className="faint">a deleted flow</span>}
      <span className="mono faint"> v{call.flow_version}</span>
    </span>
  );
}

function CallDetail({
  call,
  member,
  onHold,
}: {
  call: CallRecord;
  member: boolean;
  onHold: (id: string, holder: CallHolder | null) => void;
}) {
  const directory = useDirectory();
  return (
    <div className="card panel stack">
      <div className="panel-head" style={{ marginBottom: 0 }}>
        <h2 style={{ fontSize: 15 }}>This call</h2>
        <OutcomePill call={call} />
      </div>
      <dl className="review" style={{ gridTemplateColumns: "90px 1fr" }}>
        <dt>From</dt>
        <dd>
          <span className="mono">{placedBy(call)}</span>
          {call.caller_name ? ` ${call.caller_name}` : ""}
        </dd>
        <dt>Dialled</dt>
        <dd className="mono">{call.dialled_number || <span className="faint">not named</span>}</dd>
        {call.origin === "api" ? (
          <>
            <dt>Trunk</dt>
            <dd>{call.trunk_name ?? <span className="faint">none reached</span>}</dd>
          </>
        ) : null}
        {member || call.origin === "siprec" ? null : (
          <>
            <dt>Flow</dt>
            <dd>
              <FlowName call={call} />
            </dd>
          </>
        )}
        <dt>Started</dt>
        <dd>{new Date(call.started_at).toLocaleString(undefined, { dateStyle: "medium", timeStyle: "medium" })}</dd>
        <dt>Length</dt>
        <dd className="mono">{duration(callLength(call))}</dd>
        <dt>Final code</dt>
        <dd className="mono">{call.final_code ?? "none sent"}</dd>
        {callFacts(call).map((fact, index) => (
          <Fragment key={`${fact.label}-${index}`}>
            <dt>{fact.label}</dt>
            <dd>{fact.value}</dd>
          </Fragment>
        ))}
      </dl>
      <LegalHold call={call} member={member} onHold={onHold} />
      {member ? null : <Path call={call} directory={directory} />}
      <Recording call={call} />
      <Transcript call={call} />
      {member ? null : (
        <div className="stack-tight">
          <span className="section-title">Legs</span>
          {callLegs(call).map((leg) => (
            <LegDetail key={leg.number} leg={leg} />
          ))}
        </div>
      )}
    </div>
  );
}

/** Whether the call is kept out of the retention sweep, and the button to change that where the viewer may. */
function LegalHold({
  call,
  member,
  onHold,
}: {
  call: CallRecord;
  member: boolean;
  onHold: (id: string, holder: CallHolder | null) => void;
}) {
  const viewing = useViewing();
  const [busy, setBusy] = useState(false);
  const control = holdControl(call.legal_hold, { member, viewing: Boolean(viewing) });
  if (control.badge === null && control.action === null && control.note === null) return null;

  const change = async () => {
    setBusy(true);
    try {
      if (control.action === "hold") {
        onHold(call.id, (await api.calls.hold(call.id)).legal_hold);
        toast("The call is under legal hold: its record, recording and transcript are kept.");
      } else {
        await api.calls.release(call.id);
        onHold(call.id, null);
        toast("The hold is lifted: the retention window applies to the call again.");
      }
    } catch (error) {
      toastError(error);
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="stack-tight">
      <span className="section-title">
        Legal hold {control.badge ? <span className="pill">{control.badge}</span> : null}
      </span>
      {control.note ? <span className="faint">{control.note}</span> : null}
      {control.action ? (
        <div>
          <button className="btn" disabled={busy} onClick={() => void change()}>
            {control.action === "hold" ? "Hold this call" : "Lift the hold"}
          </button>
        </div>
      ) : null}
    </div>
  );
}

/** Each block the call passed through, under the names the flow version gives them once it has loaded. */
function Path({ call, directory }: { call: CallRecord; directory: Directory }) {
  const flowId = call.flow_id;
  const [flow, setFlow] = useState<Flow | null>(null);
  const [loading, setLoading] = useState(flowId !== null);
  // The other flows the call was handed to, each at the version the trace names, by `flowVersionKey`. One that
  // cannot be read (the flow was deleted since) is null, and its blocks are named by their ids.
  const [handedTo, setHandedTo] = useState<Record<string, Flow | null>>({});

  useEffect(() => {
    if (flowId === null) return;
    api.flows
      .version(flowId, call.flow_version)
      .then(setFlow, toastError)
      .finally(() => setLoading(false));
  }, [flowId, call.flow_version]);

  const path = callPath(call.trace, call.started_at);

  useEffect(() => {
    let current = true;
    for (const named of callPath(call.trace, call.started_at).flows) {
      api.flows
        .version(named.id, named.version)
        .then(
          (loaded) => loaded,
          () => null,
        )
        .then((loaded) => {
          if (current) setHandedTo((known) => ({ ...known, [flowVersionKey(named)]: loaded }));
        });
    }
    return () => {
      current = false;
    };
  }, [call.trace, call.started_at]);

  const finished = path.finished;
  const extension = (number: string) => {
    const name = extensionName(directory, number);
    return name ? `${number} ${name}` : number;
  };

  return (
    <div className="stack-tight">
      <span className="section-title">Path</span>
      {loading ? (
        <span className="hint">Loading…</span>
      ) : path.steps.length === 0 && !finished ? (
        <span className="hint">The record of this call holds no path.</span>
      ) : (
        <ol className="path">
          {path.steps.map((step, index) => {
            const inFlow = step.flow ? (handedTo[flowVersionKey(step.flow)] ?? null) : flow;
            const label = stepLabel(step, inFlow, directory);
            const handedOver = step.flow && step.flow !== path.steps[index - 1]?.flow ? step.flow : null;
            return (
              <li key={index} className="path-step">
                <span className={`tile t-${label.family}`}>
                  <Icon name={label.icon} size={12} />
                </span>
                <span className="path-lines">
                  <span className="path-head">
                    <span className="path-title">{label.title}</span>
                    <span className="mono faint path-time">{offset(step.offset_ms)}</span>
                  </span>
                  {label.kind ? <span className="faint">{label.kind}</span> : null}
                  {handedOver ? (
                    <span className="path-note">
                      <span>
                        handed to flow <strong>{inFlow?.name ?? handedOver.id}</strong>, version {handedOver.version}
                      </span>
                    </span>
                  ) : null}
                  {step.notes.map((note, noteIndex) => (
                    <span key={noteIndex} className="path-note">
                      <span className="mono faint path-time">{offset(note.offset_ms)}</span>
                      <span>{note.text}</span>
                    </span>
                  ))}
                  {step.connected ? (
                    <span className="path-note">
                      <span className="mono faint path-time">{offset(step.connected.offset_ms)}</span>
                      <span>put through to {extension(step.connected.extension)}</span>
                    </span>
                  ) : null}
                  {step.left ? (
                    <span className="path-note">
                      <span className="mono faint path-time">{offset(step.left.offset_ms)}</span>
                      <span>
                        left by <strong>{label.leftBy}</strong>: {step.left.reason}
                      </span>
                    </span>
                  ) : null}
                </span>
              </li>
            );
          })}
          {finished ? (
            <li className="path-step">
              <span className="tile t-end">
                <Icon name="hangup" size={12} />
              </span>
              <span className="path-lines">
                <span className="path-head">
                  <span className="path-title">Ended</span>
                  <span className="mono faint path-time">{offset(finished.offset_ms)}</span>
                </span>
                <span className="path-note">{outcomeSentence(finished.outcome, directory)}</span>
              </span>
            </li>
          ) : null}
        </ol>
      )}
    </div>
  );
}

type LegCapture = { state: "loading" } | { state: "captured"; view: ExchangeView } | { state: "gone" } | { state: "failed" };

/** One leg, with what the capture kept of it for as long as it is kept. */
function LegDetail({ leg }: { leg: Leg }) {
  const [capture, setCapture] = useState<LegCapture>({ state: "loading" });

  useEffect(() => {
    api.captures.exchange(leg.sip_call_id).then(
      (view) => setCapture({ state: "captured", view }),
      (error: unknown) => {
        if (error instanceof ApiError && error.status === 404) {
          setCapture({ state: "gone" });
        } else {
          toastError(error);
          setCapture({ state: "failed" });
        }
      },
    );
  }, [leg.sip_call_id]);

  return (
    <div className="leg stack-tight">
      <div className="panel-head" style={{ marginBottom: 0 }}>
        <span style={{ fontWeight: 600 }}>
          Leg {leg.number}, {leg.direction}
          {leg.who ? ` to ${leg.who}` : ""}
        </span>
        {capture.state === "captured" ? <PcapLink href={api.captures.pcapUrl(leg.sip_call_id)} /> : null}
      </div>
      {leg.outcome ? (
        <span className="muted" style={{ fontSize: 12.5 }}>
          {legOutcome(leg.outcome)}
          {leg.code ? <span className="mono"> {leg.code}</span> : null}
        </span>
      ) : null}
      <span className="mono faint" style={{ fontSize: 11.5, wordBreak: "break-all" }}>
        {leg.sip_call_id}
      </span>
      {capture.state === "loading" ? <span className="hint">Loading…</span> : null}
      {capture.state === "gone" ? (
        <span className="hint">
          No capture of this leg is left. Captured SIP and RTCP are kept for a limited time, or none was sent for this call;
          the path above stays.
        </span>
      ) : null}
      {capture.state === "failed" ? <span className="hint">The capture of this leg could not be read.</span> : null}
      {capture.state === "captured" ? (
        <>
          <CallQuality quality={capture.view.quality} />
          <Ladder packets={capture.view.packets} truncated={capture.view.truncated} />
        </>
      ) : null}
    </div>
  );
}

/** How a recorded call's parts read as one line: how long the recording runs in total, and in how many
 * parts, when there is more than one.
 *
 * Exported so it can be tested. The page's vitest runs in node with no DOM, so what is testable here is
 * the wording and the arithmetic rather than the markup.
 *
 * The part count is worth saying rather than hiding: a recording in two parts is NOT one continuous file,
 * there is a gap of a second or so where the call was being bridged, and somebody listening for something
 * that was said at that moment needs to know it may not be there. */
export function recordingSummary(parts: CallRecordingPart[]): string {
  const total = parts.reduce((sum, part) => sum + part.duration_ms, 0);
  const length = duration(total);
  if (parts.length <= 1) return length;
  return `${length} in ${parts.length} parts`;
}

/** A recorded call's audio, when it has any.
 *
 * Read when a call is opened rather than with the list, for the reason the transcript gives: audio is the
 * largest thing a call has. No parts shows nothing at all — most calls are not recorded, and a panel
 * saying so on every one of them would be noise.
 *
 * An operator acting as the organisation sees the parts and their lengths and gets no player, no download
 * and no delete. The API refuses all three however this renders; this only keeps them from being offered
 * a button that can only fail. */
function Recording({ call }: { call: CallRecord }) {
  const viewing = useViewing();
  const [parts, setParts] = useState<CallRecordingPart[] | null>(null);
  const [removing, setRemoving] = useState(false);

  useEffect(() => {
    setParts(null);
    let current = true;
    api.recordings.parts(call.id).then(
      (found) => {
        if (current) setParts(found);
      },
      (error) => {
        if (!current) return;
        setParts([]);
        // A call with no recording is the normal case; so is a member who may not hear this one.
        if (!(error instanceof ApiError && error.status === 404)) toastError(error);
      },
    );
    return () => {
      current = false;
    };
  }, [call.id]);

  if (parts === null || parts.length === 0) return null;

  const remove = async () => {
    try {
      await api.recordings.remove(call.id);
      setParts([]);
      setRemoving(false);
      toast("The recording has been deleted.");
    } catch (error) {
      toastError(error);
    }
  };

  return (
    <div className="stack-tight">
      {removing ? (
        <Confirm
          title="Delete this recording?"
          message="Every part of the call's audio will be permanently deleted."
          confirm="Delete"
          onConfirm={() => void remove()}
          onClose={() => setRemoving(false)}
        />
      ) : null}
      <span className="section-title">
        Recording
        <span className="mono faint"> {recordingSummary(parts)}</span>
      </span>
      {viewing ? (
        <span className="faint">{whyUnavailable("call-content")}</span>
      ) : (
        <div className="stack-tight">
          {parts.map((part) => (
            <div key={part.position} className="stack-tight">
              {parts.length > 1 ? (
                <span className="label">
                  Part {part.position} <span className="mono faint">{duration(part.duration_ms)}</span>
                </span>
              ) : null}
              <audio
                controls
                preload="none"
                src={api.recordings.audioUrl(call.id, part.position)}
                style={{ width: "100%" }}
                aria-label={`Recorded call, part ${part.position}`}
              />
            </div>
          ))}
          <div className="row">
            {parts.map((part) => (
              <a
                key={part.position}
                className="link"
                href={api.recordings.audioUrl(call.id, part.position)}
                download={callPartFileName(call.id, part)}
              >
                Download{parts.length > 1 ? ` part ${part.position}` : ""}
              </a>
            ))}
            <button className="link danger" type="button" onClick={() => setRemoving(true)}>
              Delete
            </button>
          </div>
        </div>
      )}
    </div>
  );
}

/** What was said on the call, where a Transcribe step in its flow made a transcript of it.
 *
 * Read when a call is opened rather than with the list: a transcript is the largest thing a call has, and
 * a hundred of them would be megabytes for a column nobody looked at. Not found is the ordinary answer and
 * shows nothing at all — most calls are not transcribed, and a panel saying so on every one of them would
 * be noise. */
function Transcript({ call }: { call: CallRecord }) {
  const viewing = useViewing();
  const [transcript, setTranscript] = useState<CallTranscript | null>(null);
  const [looked, setLooked] = useState(false);

  useEffect(() => {
    setTranscript(null);
    setLooked(false);
    // An operator acting as the organisation is refused the transcript, so it is not asked for: a request
    // that can only be refused would toast on every call they opened.
    if (viewing) return;
    let current = true;
    api.transcripts.get(call.id).then(
      (found) => {
        if (current) {
          setTranscript(found);
          setLooked(true);
        }
      },
      (error) => {
        if (!current) return;
        setLooked(true);
        // A call with no transcript is the normal case, not a failure worth a toast.
        if (!(error instanceof ApiError && error.status === 404)) toastError(error);
      },
    );
    return () => {
      current = false;
    };
  }, [call.id, viewing]);

  if (viewing) {
    return (
      <div className="stack-tight">
        <span className="section-title">What was said</span>
        <span className="faint">{whyUnavailable("call-content")}</span>
      </div>
    );
  }
  if (!looked || transcript === null) return null;

  return (
    <div className="stack-tight">
      <span className="section-title">
        What was said
        {transcript.language ? <span className="mono faint"> {transcript.language}</span> : null}
      </span>
      {transcript.summary ? (
        <div className="card" style={{ padding: "12px 14px" }}>
          <span className="label">Summary</span>
          <p style={{ margin: "4px 0 0" }}>{transcript.summary}</p>
        </div>
      ) : null}
      {transcript.truncated ? (
        <div className="notice warn">
          <Icon name="warning" />
          <span>
            This call was longer than a transcript is kept for. What is below is the start of the
            conversation, not the whole of it.
          </span>
        </div>
      ) : null}
      {transcript.segments.length === 0 ? (
        <span className="hint">Nothing was said on this call that could be transcribed.</span>
      ) : (
        <div className="card" style={{ padding: "12px 14px" }}>
          <dl className="review" style={{ gridTemplateColumns: "96px 1fr", rowGap: 6 }}>
            {transcript.segments.map((segment, index) => (
              <Fragment key={`${segment.start_ms}-${segment.speaker}-${index}`}>
                <dt className="mono" style={{ whiteSpace: "nowrap" }}>
                  <span className={segment.speaker === "caller" ? "c-start" : "c-people"}>
                    {segment.speaker === "caller" ? "Caller" : "Callee"}
                  </span>
                  <span className="faint"> {offset(segment.start_ms)}</span>
                </dt>
                {/* Speech, and nothing else. React escapes it, and nothing here reads it as markup or acts
                    on it: a transcript is whatever a caller chose to say into a telephone. */}
                <dd>{segment.text}</dd>
              </Fragment>
            ))}
          </dl>
        </div>
      )}
    </div>
  );
}
