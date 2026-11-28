// What the end-to-end test asserts about a browser leg, read out of the SDP the browser negotiated and
// the statistics it keeps. Pure functions over plain data, so they are tested without a browser; the
// page (phone.ts) feeds them what the browser really has.

export interface SdpFacts {
  /** The transport on the first `m=audio` line, `UDP/TLS/RTP/SAVPF` for a WebRTC leg. */
  transport: string;
  iceUfrag: boolean;
  fingerprint: boolean;
  iceLite: boolean;
  rtcpMux: boolean;
  /** The `a=setup` role, when the section names one. */
  setup: string | null;
  /** The codecs the section lists, by name and clock rate (`opus/48000/2`), in the order listed. */
  codecs: string[];
}

/** The first audio section of an SDP, read for what a WebRTC leg is made of. */
export function sdpFacts(sdp: string): SdpFacts {
  const lines = sdp.split(/\r?\n/);
  const media = lines.findIndex((line) => line.startsWith("m=audio "));
  if (media === -1) {
    throw new Error("the SDP has no audio section");
  }
  const mediaLine = lines[media] ?? "";
  const [, , transport = "", ...formats] = mediaLine.slice(2).split(" ");
  const sessionLines = lines.slice(0, media);
  const rest = lines.slice(media + 1);
  const next = rest.findIndex((line) => line.startsWith("m="));
  const section = next === -1 ? rest : rest.slice(0, next);
  const mine = [...sessionLines, ...section];
  const has = (prefix: string) => mine.some((line) => line.startsWith(prefix));
  const setup = section.find((line) => line.startsWith("a=setup:"));
  const names = new Map<string, string>();
  for (const line of section) {
    const found = /^a=rtpmap:(\d+) (\S+)/.exec(line);
    if (found?.[1] !== undefined && found[2] !== undefined) {
      names.set(found[1], found[2]);
    }
  }
  return {
    transport,
    iceUfrag: has("a=ice-ufrag:"),
    fingerprint: has("a=fingerprint:"),
    iceLite: has("a=ice-lite"),
    rtcpMux: has("a=rtcp-mux"),
    setup: setup === undefined ? null : setup.slice("a=setup:".length),
    codecs: formats.map((format) => names.get(format) ?? `static-${format}`),
  };
}

type Entry = Record<string, unknown>;

export interface DirectionSummary {
  packets: number;
  bytes: number;
  codec: string | null;
}

export interface InboundSummary extends DirectionSummary {
  /** Samples the browser played out, and the energy of them: a tone has some, silence has none. */
  samples: number;
  energy: number;
}

export interface StatsSummary {
  dtlsState: string | null;
  iceState: string | null;
  /** Whether a candidate pair was nominated and succeeded. */
  pairSucceeded: boolean;
  /**
   * The type (`host`, `srflx`, `prflx` or `relay`) of the selected pair's local and remote candidates, and
   * for a local relay candidate the protocol the browser reached the TURN server over. Null while no pair
   * is selected.
   */
  selectedPair: { local: string | null; remote: string | null; relayProtocol: string | null } | null;
  inbound: InboundSummary | null;
  outbound: DirectionSummary | null;
}

function number(entry: Entry, name: string): number {
  const value = entry[name];
  return typeof value === "number" && Number.isFinite(value) ? value : 0;
}

function string(entry: Entry, name: string): string | null {
  const value = entry[name];
  return typeof value === "string" ? value : null;
}

/** The audio statistics a call is judged on, out of a `getStats()` report's entries. */
export function selectedPair(entries: Entry[]): StatsSummary["selectedPair"] {
  const byId = new Map<string, Entry>();
  for (const entry of entries) {
    const id = string(entry, "id");
    if (id !== null) {
      byId.set(id, entry);
    }
  }
  const transport = entries.find((entry) => entry["type"] === "transport");
  const chosen = transport === undefined ? null : string(transport, "selectedCandidatePairId");
  // Firefox has no selectedCandidatePairId: its pair is the nominated one that succeeded.
  const pair =
    (chosen === null ? undefined : byId.get(chosen)) ??
    entries.find(
      (entry) => entry["type"] === "candidate-pair" && entry["nominated"] === true && entry["state"] === "succeeded",
    );
  if (pair === undefined) {
    return null;
  }
  const candidate = (name: string): Entry | undefined => {
    const id = string(pair, name);
    return id === null ? undefined : byId.get(id);
  };
  const local = candidate("localCandidateId");
  const remote = candidate("remoteCandidateId");
  return {
    local: local === undefined ? null : string(local, "candidateType"),
    remote: remote === undefined ? null : string(remote, "candidateType"),
    relayProtocol: local === undefined ? null : string(local, "relayProtocol"),
  };
}

export function summariseStats(entries: Entry[]): StatsSummary {
  const codecs = new Map<string, string>();
  for (const entry of entries) {
    if (entry["type"] === "codec") {
      const id = string(entry, "id");
      const mime = string(entry, "mimeType");
      if (id !== null && mime !== null) {
        codecs.set(id, mime);
      }
    }
  }
  const codecOf = (entry: Entry): string | null => {
    const id = string(entry, "codecId");
    return id === null ? null : (codecs.get(id) ?? null);
  };
  const audio = (type: string) =>
    entries.find((entry) => entry["type"] === type && (entry["kind"] ?? entry["mediaType"]) === "audio");
  const transport = entries.find((entry) => entry["type"] === "transport");
  const inbound = audio("inbound-rtp");
  const outbound = audio("outbound-rtp");
  return {
    dtlsState: transport === undefined ? null : string(transport, "dtlsState"),
    iceState: transport === undefined ? null : string(transport, "iceState"),
    pairSucceeded: entries.some(
      (entry) =>
        entry["type"] === "candidate-pair" && entry["nominated"] === true && entry["state"] === "succeeded",
    ),
    selectedPair: selectedPair(entries),
    inbound:
      inbound === undefined
        ? null
        : {
            packets: number(inbound, "packetsReceived"),
            bytes: number(inbound, "bytesReceived"),
            codec: codecOf(inbound),
            samples: number(inbound, "totalSamplesReceived"),
            energy: number(inbound, "totalAudioEnergy"),
          },
    outbound:
      outbound === undefined
        ? null
        : {
            packets: number(outbound, "packetsSent"),
            bytes: number(outbound, "bytesSent"),
            codec: codecOf(outbound),
          },
  };
}
