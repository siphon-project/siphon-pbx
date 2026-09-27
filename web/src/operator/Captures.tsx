import { useEffect, useState } from "react";
import { api } from "../api/client";
import type { ExchangeKind, ExchangeSummary, ExchangeView } from "../api/types";
import { exchangeLength, kindLabel, whose, whoseSentence } from "../capture";
import { CallQuality, KindPicker, KindTile, Ladder, PcapLink } from "../components/Capture";
import { Empty, Topbar, WindowPicker } from "../components/Page";
import { toastError } from "../components/Toasts";
import { ago } from "../format";

export function Captures() {
  const [hours, setHours] = useState(24);
  const [kind, setKind] = useState<ExchangeKind | null>("call");
  const [exchanges, setExchanges] = useState<ExchangeSummary[] | null>(null);
  const [selected, setSelected] = useState<string | null>(null);

  useEffect(() => {
    setExchanges(null);
    api.operator.captures.list(hours, 200, kind).then(setExchanges, toastError);
  }, [hours, kind]);

  return (
    <>
      <Topbar
        title="Captured SIP"
        note={exchanges ? `${exchanges.length} ${kind ? `${kindLabel(kind)}s` : "exchanges"} captured` : undefined}
        actions={<WindowPicker hours={hours} onChange={setHours} />}
      />
      <div className="page stack">
        <KindPicker kind={kind} onChange={setKind} />
        {exchanges === null ? (
          <div className="loading">Loading…</div>
        ) : exchanges.length === 0 ? (
          <div className="card">
            <Empty title={kind ? `Nothing captured that is a ${kindLabel(kind)}` : "Nothing captured yet"}>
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
                    <th>Message</th>
                    <th style={{ width: 200 }}>Organisation</th>
                    <th style={{ width: 110 }}>Packets</th>
                    <th style={{ width: 90 }}>Length</th>
                  </tr>
                </thead>
                <tbody>
                  {exchanges.map((exchange) => {
                    const length = exchangeLength(exchange);
                    const attributed = whose(exchange.attributed);
                    return (
                      <tr
                        key={exchange.call_id}
                        className={exchange.call_id === selected ? "clickable selected" : "clickable"}
                        onClick={() => setSelected(exchange.call_id)}
                      >
                        <td className="faint">{ago(exchange.started_at)}</td>
                        <td>
                          <span className="row" style={{ gap: 8, alignItems: "center" }}>
                            <KindTile kind={exchange.kind} />
                            <span className="stack-tight" style={{ gap: 2, minWidth: 0 }}>
                              <span style={{ fontWeight: 500 }}>{exchange.first_line ?? kindLabel(exchange.kind)}</span>
                              <span className="mono faint call-id">{exchange.call_id}</span>
                            </span>
                          </span>
                        </td>
                        <td>
                          {attributed.organisation ? (
                            <span className="stack-tight" style={{ gap: 2 }}>
                              <span>{attributed.organisation}</span>
                              {attributed.peer ? (
                                <span className="faint" style={{ fontSize: 12 }}>
                                  {attributed.peer}
                                </span>
                              ) : null}
                            </span>
                          ) : (
                            <span className="faint" title="It names no organisation's SIP domain and no trunk of one.">
                              no organisation
                            </span>
                          )}
                        </td>
                        <td className="mono muted">
                          {exchange.sip_packets} SIP
                          {exchange.rtcp_packets ? ` · ${exchange.rtcp_packets} RTCP` : ""}
                        </td>
                        <td className="mono faint">{length ?? "—"}</td>
                      </tr>
                    );
                  })}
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
  const [exchange, setExchange] = useState<ExchangeView | null>(null);

  useEffect(() => {
    setExchange(null);
    api.operator.captures.exchange(callId).then(setExchange, toastError);
  }, [callId]);

  if (!exchange) return <div className="card panel loading">Loading…</div>;

  return (
    <div className="card panel stack">
      <div className="panel-head" style={{ marginBottom: 0 }}>
        <h2 style={{ fontSize: 15 }}>This exchange</h2>
        <PcapLink href={api.operator.captures.pcapUrl(callId)} />
      </div>
      <span className="mono faint" style={{ fontSize: 11.5, wordBreak: "break-all" }}>
        {exchange.call_id}
      </span>
      <span className="muted">{whoseSentence(exchange.attributed)}</span>
      <CallQuality quality={exchange.quality} />
      <Ladder packets={exchange.packets} truncated={exchange.truncated} />
    </div>
  );
}
