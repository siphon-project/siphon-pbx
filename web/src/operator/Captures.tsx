// Every call the capture saw, traffic no organisation's flow took included: the SIP ladder, what the
// RTCP said about how it sounded, the whole thing as a pcap, and the organisation that took it.

import { useEffect, useState } from "react";
import { api } from "../api/client";
import type { CallSummary, CallView } from "../api/types";
import { CallQuality, Ladder, PcapLink } from "../components/Capture";
import { Empty, Topbar, WindowPicker } from "../components/Page";
import { toastError } from "../components/Toasts";
import { ago, duration } from "../format";

export function Captures() {
  const [hours, setHours] = useState(24);
  const [calls, setCalls] = useState<CallSummary[] | null>(null);
  const [selected, setSelected] = useState<string | null>(null);

  useEffect(() => {
    setCalls(null);
    api.operator.captures.list(hours, 200).then(setCalls, toastError);
  }, [hours]);

  return (
    <>
      <Topbar title="Calls" note={calls ? `${calls.length} captured` : undefined} actions={<WindowPicker hours={hours} onChange={setHours} />} />
      <div className="page">
        {calls === null ? (
          <div className="loading">Loading…</div>
        ) : calls.length === 0 ? (
          <div className="card">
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
          </div>
        ) : (
          <div className="split">
            <div className="card" style={{ overflow: "hidden" }}>
              <table className="table">
                <thead>
                  <tr>
                    <th style={{ width: 120 }}>Started</th>
                    <th>Call</th>
                    <th style={{ width: 170 }}>Organisation</th>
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
                      <td>{call.claimed_by ? call.claimed_by.organisation : <span className="faint">no flow took it</span>}</td>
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
            {selected ? <CaptureDetail key={selected} callId={selected} /> : null}
          </div>
        )}
      </div>
    </>
  );
}

function CaptureDetail({ callId }: { callId: string }) {
  const [call, setCall] = useState<CallView | null>(null);

  useEffect(() => {
    setCall(null);
    api.operator.captures.call(callId).then(setCall, toastError);
  }, [callId]);

  if (!call) return <div className="card panel loading">Loading…</div>;

  return (
    <div className="card panel stack">
      <div className="panel-head" style={{ marginBottom: 0 }}>
        <h2 style={{ fontSize: 15 }}>This call</h2>
        <PcapLink href={api.operator.captures.pcapUrl(callId)} />
      </div>
      <span className="mono faint" style={{ fontSize: 11.5, wordBreak: "break-all" }}>
        {call.call_id}
      </span>
      <span className="muted">
        {call.claimed_by ? `Taken by a flow of ${call.claimed_by.organisation}.` : "No organisation's flow took this call."}
      </span>
      <CallQuality quality={call.quality} />
      <Ladder packets={call.packets} truncated={call.truncated} />
    </div>
  );
}
