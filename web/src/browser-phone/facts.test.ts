import { describe, expect, it } from "vitest";
import { sdpFacts, selectedPair, summariseStats } from "./facts";

// A browser's offer and an ICE-lite engine's answer, in the shape each really writes them (RFC 8839,
// RFC 8843, RFC 5763): trimmed to the audio section, with the fields the test asserts on.
const browserOffer = [
  "v=0",
  "o=- 4611731400430051336 2 IN IP4 127.0.0.1",
  "s=-",
  "t=0 0",
  "a=group:BUNDLE 0",
  "m=audio 9 UDP/TLS/RTP/SAVPF 111 63 9 0 8 101",
  "c=IN IP4 0.0.0.0",
  "a=ice-ufrag:Zq3f",
  "a=ice-pwd:0123456789012345678901",
  "a=fingerprint:sha-256 00:11:22:33:44:55:66:77:88:99:AA:BB:CC:DD:EE:FF:00:11:22:33:44:55:66:77:88:99:AA:BB:CC:DD:EE:FF",
  "a=setup:actpass",
  "a=mid:0",
  "a=rtcp-mux",
  "a=rtpmap:111 opus/48000/2",
  "a=rtpmap:63 red/48000/2",
  "a=rtpmap:9 G722/8000",
  "a=rtpmap:0 PCMU/8000",
  "a=rtpmap:8 PCMA/8000",
  "a=rtpmap:101 telephone-event/8000",
  "",
].join("\r\n");

const engineAnswer = [
  "v=0",
  "o=- 1 1 IN IP4 127.0.0.1",
  "s=-",
  "t=0 0",
  "a=ice-lite",
  "m=audio 30010 UDP/TLS/RTP/SAVPF 111 101",
  "c=IN IP4 127.0.0.1",
  "a=ice-ufrag:abcd",
  "a=ice-pwd:abcdefghijklmnopqrstuv",
  "a=fingerprint:sha-256 AA:BB",
  "a=setup:active",
  "a=rtcp-mux",
  "a=rtpmap:111 opus/48000/2",
  "a=rtpmap:101 telephone-event/8000",
  "",
].join("\r\n");

const plainOffer = [
  "v=0",
  "o=- 1 1 IN IP4 192.0.2.10",
  "s=-",
  "c=IN IP4 192.0.2.10",
  "t=0 0",
  "m=audio 4000 RTP/AVP 8 0",
  "a=rtpmap:8 PCMA/8000",
  "",
].join("\r\n");

describe("what an SDP says about a WebRTC leg", () => {
  it("reads a browser's offer: DTLS-SRTP over UDP, ICE credentials, a fingerprint, Opus first", () => {
    const facts = sdpFacts(browserOffer);
    expect(facts.transport).toBe("UDP/TLS/RTP/SAVPF");
    expect(facts.iceUfrag).toBe(true);
    expect(facts.fingerprint).toBe(true);
    expect(facts.iceLite).toBe(false);
    expect(facts.rtcpMux).toBe(true);
    expect(facts.setup).toBe("actpass");
    expect(facts.codecs[0]).toBe("opus/48000/2");
    expect(facts.codecs).toContain("PCMA/8000");
  });

  it("reads the engine's answer: ICE-lite, the DTLS role it took, and Opus alone beside telephone-event", () => {
    const facts = sdpFacts(engineAnswer);
    expect(facts.iceLite).toBe(true);
    expect(facts.setup).toBe("active");
    expect(facts.codecs).toEqual(["opus/48000/2", "telephone-event/8000"]);
  });

  it("reads a plain leg as none of that, which is the positive control for the two above", () => {
    const facts = sdpFacts(plainOffer);
    expect(facts.transport).toBe("RTP/AVP");
    expect(facts.iceUfrag).toBe(false);
    expect(facts.fingerprint).toBe(false);
    expect(facts.iceLite).toBe(false);
    expect(facts.setup).toBeNull();
  });

  it("names a static payload type it has no rtpmap for rather than losing it", () => {
    const facts = sdpFacts("v=0\r\nm=audio 4000 RTP/AVP 0 8\r\n");
    expect(facts.codecs).toEqual(["static-0", "static-8"]);
  });

  it("says so when there is no audio to read", () => {
    expect(() => sdpFacts("v=0\r\nm=video 4000 RTP/AVP 96\r\n")).toThrow("no audio section");
  });
});

describe("what a call's statistics say", () => {
  const report = [
    { type: "transport", dtlsState: "connected", iceState: "connected" },
    { type: "candidate-pair", nominated: true, state: "succeeded" },
    { type: "codec", id: "C1", mimeType: "audio/opus" },
    { type: "inbound-rtp", kind: "audio", codecId: "C1", packetsReceived: 240, bytesReceived: 9000, totalSamplesReceived: 230400, totalAudioEnergy: 0.5 },
    { type: "outbound-rtp", kind: "audio", codecId: "C1", packetsSent: 250, bytesSent: 10000 },
    { type: "inbound-rtp", kind: "video", packetsReceived: 99 },
  ];

  it("reads the transport, the nominated pair and both directions of the audio", () => {
    expect(summariseStats(report)).toEqual({
      dtlsState: "connected",
      iceState: "connected",
      pairSucceeded: true,
      selectedPair: { local: null, remote: null, relayProtocol: null },
      inbound: { packets: 240, bytes: 9000, codec: "audio/opus", samples: 230400, energy: 0.5 },
      outbound: { packets: 250, bytes: 10000, codec: "audio/opus" },
    });
  });

  it("reads a call that got nowhere as nothing, not as a pass", () => {
    const summary = summariseStats([{ type: "transport", dtlsState: "new", iceState: "checking" }]);
    expect(summary.pairSucceeded).toBe(false);
    expect(summary.inbound).toBeNull();
    expect(summary.outbound).toBeNull();
    expect(summary.dtlsState).toBe("new");
  });

  it("does not count a pair that was not nominated", () => {
    expect(
      summariseStats([{ type: "candidate-pair", nominated: false, state: "succeeded" }]).pairSucceeded,
    ).toBe(false);
    expect(
      summariseStats([{ type: "candidate-pair", nominated: true, state: "in-progress" }]).pairSucceeded,
    ).toBe(false);
  });
});

describe("which candidates the selected pair is made of", () => {
  const entries = (localType: string, relayProtocol?: string) => [
    { type: "transport", id: "T", selectedCandidatePairId: "P" },
    { type: "candidate-pair", id: "P", nominated: true, state: "succeeded", localCandidateId: "L", remoteCandidateId: "R" },
    { type: "candidate-pair", id: "Q", nominated: false, state: "failed", localCandidateId: "L2", remoteCandidateId: "R" },
    { type: "local-candidate", id: "L", candidateType: localType, ...(relayProtocol === undefined ? {} : { relayProtocol }) },
    { type: "local-candidate", id: "L2", candidateType: "host" },
    { type: "remote-candidate", id: "R", candidateType: "host" },
  ];

  it("reads a relayed pair as relay, and the protocol the TURN server was reached over", () => {
    expect(selectedPair(entries("relay", "udp"))).toEqual({ local: "relay", remote: "host", relayProtocol: "udp" });
  });

  it("tells a relayed pair from a direct one, which is the positive control for the relay assertion", () => {
    expect(selectedPair(entries("host"))).toEqual({ local: "host", remote: "host", relayProtocol: null });
  });

  it("follows the transport's selection, not just any pair that succeeded", () => {
    const report = [
      { type: "transport", id: "T", selectedCandidatePairId: "P" },
      { type: "candidate-pair", id: "O", nominated: true, state: "succeeded", localCandidateId: "L0", remoteCandidateId: "R" },
      { type: "candidate-pair", id: "P", nominated: true, state: "succeeded", localCandidateId: "L", remoteCandidateId: "R" },
      { type: "local-candidate", id: "L0", candidateType: "host" },
      { type: "local-candidate", id: "L", candidateType: "relay" },
      { type: "remote-candidate", id: "R", candidateType: "host" },
    ];
    expect(selectedPair(report)?.local).toBe("relay");
  });

  it("falls back to the nominated pair without a transport selection, as Firefox reports it", () => {
    const report = entries("srflx").filter((entry) => entry.type !== "transport");
    expect(selectedPair(report)?.local).toBe("srflx");
  });

  it("is nothing while no pair was chosen", () => {
    expect(selectedPair([{ type: "transport", id: "T" }])).toBeNull();
    expect(selectedPair([{ type: "candidate-pair", id: "P", nominated: false, state: "waiting" }])).toBeNull();
  });
});
