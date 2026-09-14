// Calls, as the capture saw them: the SIP ladder, what the RTCP said about how it sounded, and the
// whole thing as a pcap. An organisation sees the calls its own flows took; the operator sees every
// call, with the organisation that took it.

import { useEffect, useState } from "react";
import type { CaptureSource } from "../api/client";
import type { CallSummary, CallView, PacketView } from "../api/types";
import { Icon } from "../components/Icon";
import { Empty, Topbar } from "../components/Page";
import { toastError } from "../components/Toasts";
import { ago, duration, offset } from "../format";

const WINDOWS = [
  { hours: 1, label: "Last hour" },
  { hours: 24, label: "Last day" },
  { hours: 24 * 7, label: "Last week" },
];

function mosTone(mos: number): string {
  if (mos >= 4) return "ok";
  if (mos >= 3.4) return "warn";
  return "crit";
}

export function Calls({ source, operator }: { source: CaptureSource; operator: boolean }) {
  const [hours, setHours] = useState(24);
  const [calls, setCalls] = useState<CallSummary[] | null>(null);
  const [selected, setSelected] = useState<string | null>(null);

  useEffect(() => {
    setCalls(null);
    source.list(hours, 200).then(setCalls, toastError);
  }, [hours, source]);

  return (
    <>
      <Topbar
        title="Calls"
        note={calls ? `${calls.length} captured` : undefined}
        actions={
          <div className="seg" style={{ width: 300 }}>
            {WINDOWS.map((window) => (
              <button key={window.hours} type="button" className={hours === window.hours ? "on" : ""} onClick={() => setHours(window.hours)}>
                {window.label}
              </button>
            ))}
          </div>
        }
      />
      <div className="page">
        {calls === null ? (
          <div className="loading">Loading…</div>
        ) : calls.length === 0 ? (
          <div className="card">
            {operator ? (
              <Empty title="Nothing captured yet">
                <span>
                  siphon-pbx keeps every SIP message and RTCP report that siphon-sip and siphon-rtp send it over HEP, so any
                  call can be read back afterwards. The telephony compose stack sends them already; anywhere else, point
                  both at port 9060 of this machine.
                </span>
                <code className="mono hep-hint">
                  siphon-sip: tracing.hep.endpoint
                  <br />
                  siphon-rtp: SIPHON_RTP_HEP_COLLECTOR
                </code>
              </Empty>
            ) : (
              <Empty title="No calls yet">
                <span>Every call a flow of this organisation takes shows up here, with what was said on the wire.</span>
              </Empty>
            )}
          </div>
        ) : (
          <div className="split">
            <div className="card" style={{ overflow: "hidden" }}>
              <table className="table">
                <thead>
                  <tr>
                    <th style={{ width: 120 }}>Started</th>
                    <th>Call</th>
                    {operator ? <th style={{ width: 170 }}>Organisation</th> : null}
                    <th style={{ width: 110 }}>Packets</th>
                    <th style={{ width: 90 }}>Length</th>
                  </tr>
                </thead>
                <tbody>
                  {calls.map((call) => (
                    <tr
                      key={call.call_id}
                      className={call.call_id === selected ? "clickable selected" : "clickable"}
                      onClick={() => setSelected(call.call_id)}
                    >
                      <td className="faint">{ago(call.started_at)}</td>
                      <td>
                        <span className="stack-tight" style={{ gap: 2 }}>
                          <span style={{ fontWeight: 500 }}>{call.first_line ?? "media only"}</span>
                          <span className="mono faint call-id">{call.call_id}</span>
                        </span>
                      </td>
                      {operator ? (
                        <td>{call.claimed_by ? call.claimed_by.organisation : <span className="faint">no flow took it</span>}</td>
                      ) : null}
                      <td className="mono muted">
                        {call.sip_packets} SIP
                        {call.rtcp_packets ? ` · ${call.rtcp_packets} RTCP` : ""}
                      </td>
                      <td className="mono faint">
                        {duration(Math.max(0, Date.parse(call.ended_at) - Date.parse(call.started_at)))}
                      </td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
            {selected ? <CallDetail key={selected} callId={selected} source={source} operator={operator} /> : null}
          </div>
        )}
      </div>
    </>
  );
}

function CallDetail({ callId, source, operator }: { callId: string; source: CaptureSource; operator: boolean }) {
  const [call, setCall] = useState<CallView | null>(null);
  const [open, setOpen] = useState<number | null>(null);

  useEffect(() => {
    setCall(null);
    source.call(callId).then(setCall, toastError);
  }, [callId, source]);

  if (!call) return <div className="card panel loading">Loading…</div>;

  return (
    <div className="card panel stack">
      <div className="panel-head" style={{ marginBottom: 0 }}>
        <h2 style={{ fontSize: 15 }}>This call</h2>
        <a className="btn small" href={source.pcapUrl(callId)} download>
          <Icon name="upload" size={13} strokeWidth={1.8} />
          Download pcap
        </a>
      </div>
      <span className="mono faint" style={{ fontSize: 11.5, wordBreak: "break-all" }}>
        {call.call_id}
      </span>
      {operator ? (
        <span className="muted">
          {call.claimed_by ? `Taken by a flow of ${call.claimed_by.organisation}.` : "No organisation's flow took this call."}
        </span>
      ) : null}

      {call.quality ? (
        <div className="quality">
          <div className={`pill ${mosTone(call.quality.mos)}`} style={{ height: 26, fontSize: 13 }}>
            MOS {call.quality.mos.toFixed(2)}
          </div>
          <dl className="review" style={{ gridTemplateColumns: "120px 1fr" }}>
            <dt>Lost</dt>
            <dd className="mono">
              {call.quality.worst_loss_percent.toFixed(1)}% worst · {call.quality.mean_loss_percent.toFixed(1)}% average
            </dd>
            <dt>Jitter</dt>
            <dd className="mono">
              {call.quality.worst_jitter_ms.toFixed(0)} ms worst · {call.quality.mean_jitter_ms.toFixed(0)} ms average
            </dd>
            <dt>Round trip</dt>
            <dd className="mono">
              {call.quality.round_trip_ms === null ? "not reported" : `${call.quality.round_trip_ms.toFixed(0)} ms`}
            </dd>
            <dt>Reports</dt>
            <dd className="mono">{call.quality.reports}</dd>
          </dl>
          <span className="hint">
            What the far end heard, from its RTCP. siphon-rtp scores the leg it carries itself.
          </span>
        </div>
      ) : (
        <span className="hint">No RTCP was captured for this call, so there is nothing to say about how it sounded.</span>
      )}

      <div className="stack-tight">
        <span className="section-title">On the wire</span>
        {call.packets.map((packet, index) => (
          <Message key={index} packet={packet} open={open === index} onToggle={() => setOpen(open === index ? null : index)} />
        ))}
        {call.truncated ? <span className="hint">Only the first packets are shown; the pcap has the rest.</span> : null}
      </div>
    </div>
  );
}

function Message({ packet, open, onToggle }: { packet: PacketView; open: boolean; onToggle: () => void }) {
  const sip = packet.protocol === 1;
  return (
    <div className={open ? "message open" : "message"}>
      <button type="button" className="message-head" onClick={onToggle} disabled={!packet.text}>
        <span className="mono faint message-time">{offset(packet.offset_ms)}</span>
        <span className={`tile ${sip ? "t-start" : "t-people"}`} style={{ width: 20, height: 20, borderRadius: 6 }}>
          <Icon name={sip ? "phone" : "pulse"} size={12} />
        </span>
        <span className="message-lines">
          <span className="message-summary">{packet.summary ?? (sip ? "SIP" : "RTCP report")}</span>
          <span className="mono faint message-hosts">
            {packet.source_address}:{packet.source_port} → {packet.destination_address}:{packet.destination_port}
          </span>
        </span>
        <span className="mono faint message-bytes">{packet.bytes} B</span>
      </button>
      {open && packet.text ? <pre className="message-body mono">{packet.text}</pre> : null}
    </div>
  );
}
