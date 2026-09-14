// What the capture kept of a call, as the call log and the operator's list of captured traffic both
// show it: the pcap, what the RTCP said about how it sounded, and the SIP ladder.

import { useState } from "react";
import type { PacketView, Quality } from "../api/types";
import { offset } from "../format";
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

export function CallQuality({ quality }: { quality: Quality | null }) {
  if (!quality) {
    return <span className="hint">No RTCP was captured for this call, so there is nothing to say about how it sounded.</span>;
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
        <dd className="mono">{quality.round_trip_ms === null ? "not reported" : `${quality.round_trip_ms.toFixed(0)} ms`}</dd>
        <dt>Reports</dt>
        <dd className="mono">{quality.reports}</dd>
      </dl>
      <span className="hint">What the far end heard, from its RTCP. siphon-rtp scores the leg it carries itself.</span>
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
