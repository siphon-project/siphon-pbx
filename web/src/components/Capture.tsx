// What the capture kept of a call, as the call log and the operator's list of captured traffic both
// show it: the pcap, what the RTCP said about how it sounded, and the SIP ladder.

import { useState } from "react";
import type { ExchangeKind, ExchangeSummary, PacketView, Quality } from "../api/types";
import { KINDS, exchangeLength, kindIcon, kindLabel, kindTone } from "../capture";
import { ago, offset } from "../format";
import { Icon } from "./Icon";

function mosTone(mos: number): string {
  if (mos >= 4) return "ok";
  if (mos >= 3.4) return "warn";
  return "crit";
}

/** The browser downloads the pcap itself, from the capture's own URL. */
export function PcapLink({ href }: { href: string }) {
  return (
    <a className="btn small" href={href} download>
      <Icon name="upload" size={13} strokeWidth={1.8} />
      Download pcap
    </a>
  );
}

/** Which kind of exchange a list keeps. Calls by default: a public SIP port collects far more
 *  keepalives and registrations than calls, so an unfiltered page would be nothing else. */
export function KindPicker({ kind, onChange }: { kind: ExchangeKind | null; onChange: (kind: ExchangeKind | null) => void }) {
  return (
    <div className="seg">
      {KINDS.map((entry) => (
        <button key={entry.value ?? "all"} type="button" className={kind === entry.value ? "on" : ""} onClick={() => onChange(entry.value)}>
          {entry.label}
        </button>
      ))}
    </div>
  );
}

/** What an exchange is, as an icon tile: a registration is not a call and does not read as one. */
export function KindTile({ kind, size = 20 }: { kind: ExchangeKind; size?: number }) {
  return (
    <span className={`tile ${kindTone(kind)}`} style={{ width: size, height: size, borderRadius: "var(--radius-sm)" }} title={kindLabel(kind)}>
      <Icon name={kindIcon(kind)} size={Math.round(size * 0.6)} />
    </span>
  );
}

/** One peer's recent SIP, newest first: what arrived or was sent, when, and the pcap of each. */
export function SipTrace({
  exchanges,
  pcapUrl,
  empty,
}: {
  exchanges: ExchangeSummary[] | null;
  pcapUrl: (callId: string) => string;
  empty: string;
}) {
  if (exchanges === null) return <span className="faint">Loading…</span>;
  if (exchanges.length === 0) return <span className="faint">{empty}</span>;
  return (
    <div className="stack-tight">
      {exchanges.map((exchange) => {
        const length = exchangeLength(exchange);
        return (
          <div key={exchange.call_id} className="row" style={{ gap: 10, alignItems: "center" }}>
            <KindTile kind={exchange.kind} />
            <span className="stack-tight" style={{ gap: 2, minWidth: 0, flex: 1 }}>
              <span style={{ fontSize: 13, wordBreak: "break-all" }}>{exchange.first_line ?? kindLabel(exchange.kind)}</span>
              <span className="row faint" style={{ gap: 10, fontSize: 12, flexWrap: "wrap" }}>
                <span>{ago(exchange.started_at)}</span>
                <span className="mono">{exchange.sip_packets} SIP</span>
                {length ? <span className="mono">{length}</span> : null}
              </span>
            </span>
            <a className="link" href={pcapUrl(exchange.call_id)} download>
              pcap
            </a>
          </div>
        );
      })}
    </div>
  );
}

/**
 * The round trip, or why there is none. Null is the common case on a relayed leg: a round trip needs a
 * sender report captured in this call that the far end then echoed, and a leg that sends none has no
 * round trip to show, which is not the same as a fast one.
 */
export function roundTripText(roundTripMs: number | null): string {
  return roundTripMs === null ? "unknown (no sender report captured to measure it against)" : `${roundTripMs.toFixed(0)} ms`;
}

export function CallQuality({ quality }: { quality: Quality | null }) {
  if (!quality) {
    // Deliberately not "no RTCP was captured": the phones and carriers do send it, and the media engine
    // does export it, but it is filed under the media session's own identifier rather than under the
    // Call-ID of either leg that shares it — so a relayed call's reports are never found here, however
    // many of them arrived.
    return (
      <span className="hint">
        No RTCP report is filed under this Call-ID, so there is nothing to say about how it sounded. A relayed call's reports
        arrive under the media session's own identifier, which is not the Call-ID of either leg.
      </span>
    );
  }
  return (
    <div className="quality">
      <div className={`pill ${mosTone(quality.mos)}`} style={{ height: 26, fontSize: 13 }}>
        MOS {quality.mos.toFixed(2)}
      </div>
      <dl className="review" style={{ gridTemplateColumns: "120px 1fr" }}>
        <dt>Lost</dt>
        <dd className="mono">
          {quality.worst_loss_percent.toFixed(1)}% worst · {quality.mean_loss_percent.toFixed(1)}% average
        </dd>
        <dt>Jitter</dt>
        <dd className="mono">
          {quality.worst_jitter_ms.toFixed(0)} ms worst · {quality.mean_jitter_ms.toFixed(0)} ms average
        </dd>
        <dt>Round trip</dt>
        <dd className="mono">{roundTripText(quality.round_trip_ms)}</dd>
        <dt>Reports</dt>
        <dd className="mono">{quality.reports}</dd>
      </dl>
      <span className="hint">What the far end heard, from its RTCP. The media engine scores the leg it carries itself.</span>
    </div>
  );
}

/** Every captured packet in order, a SIP message opening to its text. */
export function Ladder({ packets, truncated }: { packets: PacketView[]; truncated: boolean }) {
  const [open, setOpen] = useState<number | null>(null);
  return (
    <div className="stack-tight">
      <span className="section-title">On the wire</span>
      {packets.map((packet, index) => (
        <Message key={index} packet={packet} open={open === index} onToggle={() => setOpen(open === index ? null : index)} />
      ))}
      {truncated ? <span className="hint">Only the first packets are shown; the pcap has the rest.</span> : null}
    </div>
  );
}

function Message({ packet, open, onToggle }: { packet: PacketView; open: boolean; onToggle: () => void }) {
  const sip = packet.protocol === 1;
  return (
    <div className={open ? "message open" : "message"}>
      <button type="button" className="message-head" onClick={onToggle} disabled={!packet.text}>
        <span className="mono faint message-time">{offset(packet.offset_ms)}</span>
        <span className={`tile ${sip ? "t-start" : "t-people"}`} style={{ width: 20, height: 20, borderRadius: "var(--radius-sm)" }}>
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
