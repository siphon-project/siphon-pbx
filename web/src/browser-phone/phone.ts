// The browser phone the headless end-to-end test drives (deploy/e2e/browser.sh). It asks the collector
// what to do, registers over WSS with JsSIP, places or answers one call with a fake microphone, and reports
// what the browser negotiated and measured. The collector asserts on it; this page decides nothing.
import { UA, WebSocketInterface } from "jssip";
import type { Socket } from "jssip/lib/Socket";
import { parseConfig, peerConnectionConfig, type PhoneConfig } from "./config";
import { md5ChallengeSocket, type MessageSocket } from "./digest";
import { sdpFacts, summariseStats } from "./facts";

type Report = Record<string, unknown>;

function report(event: string, data: Report = {}): Promise<unknown> {
  return fetch("/report", {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify({ event, at: Date.now(), ...data }),
  }).catch(() => undefined);
}

function sleep(milliseconds: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, milliseconds));
}

async function snapshot(connection: RTCPeerConnection): Promise<Report> {
  const entries: Report[] = [];
  (await connection.getStats()).forEach((entry: Report) => entries.push(entry));
  const facts: Report = { stats: summariseStats(entries) };
  if (connection.localDescription !== null) {
    facts["local"] = sdpFacts(connection.localDescription.sdp);
    facts["local_sdp"] = connection.localDescription.sdp;
  }
  if (connection.remoteDescription !== null) {
    facts["remote"] = sdpFacts(connection.remoteDescription.sdp);
    facts["remote_sdp"] = connection.remoteDescription.sdp;
  }
  return facts;
}

// Minimal view of what the page uses of JsSIP's session, whose own typings are loose about its emitter.
interface Session {
  // Null on an incoming call until it is answered: JsSIP makes the peer connection then and announces it with
  // `peerconnection`.
  connection: RTCPeerConnection | null;
  direction: string;
  on(event: string, listener: (data?: unknown) => void): void;
  answer(options: object): void;
  terminate(): void;
  isEstablished(): boolean;
}

async function run(config: PhoneConfig): Promise<void> {
  const ua = new UA({
    // The 401 siphon-pbx sends offers SHA-256 and MD5; JsSIP keeps the last header and computes MD5 only.
    sockets: [md5ChallengeSocket(new WebSocketInterface(config.server) as unknown as MessageSocket) as unknown as Socket],
    uri: `sip:${config.user}@${config.realm}`,
    password: config.password,
    register: true,
    // Under siphon-sip's idle close of a WebSocket: see config.ts for the arithmetic.
    register_expires: config.registerExpires,
    user_agent: "siphon-pbx-e2e-browser",
  });

  let latest: Report | null = null;
  const state: { current: Session | null } = { current: null };
  let finished = false;
  const finish = async (outcome: string, extra: Report = {}) => {
    if (finished) {
      return;
    }
    finished = true;
    await report("done", { outcome, final: latest, ...extra });
    ua.stop();
  };

  const media = async (session: Session) => {
    state.current = session;
    const player = document.getElementById("remote") as HTMLAudioElement | null;
    const play = (connection: RTCPeerConnection) => {
      // A TURN server that refuses the credential (401) or cannot be reached says so here and nowhere else:
      // the call just gathers no relay candidate. The collector asserts on it for a credential that is meant
      // to be refused.
      connection.addEventListener("icecandidateerror", (event) => {
        const failure = event as RTCPeerConnectionIceErrorEvent;
        void report("ice_candidate_error", { code: failure.errorCode, url: failure.url, text: failure.errorText });
      });
      connection.addEventListener("track", (event) => {
        if (player !== null && event.streams[0] !== undefined) {
          player.srcObject = event.streams[0];
        }
      });
    };
    if (session.connection !== null) {
      play(session.connection);
    } else {
      session.on("peerconnection", (data) => {
        play((data as { peerconnection: RTCPeerConnection }).peerconnection);
      });
    }
    session.on("confirmed", () => {
      void report("confirmed", {});
    });
    session.on("failed", (data) => {
      const cause = (data as { cause?: string } | undefined)?.cause ?? "unknown";
      void finish("failed", { cause });
    });
    session.on("ended", (data) => {
      const cause = (data as { cause?: string } | undefined)?.cause ?? "unknown";
      void finish(latest === null ? "ended_without_media" : "ended", { cause });
    });
  };

  // Measure the call: once it is established, hold it for `talkSeconds`, taking a reading every second so a
  // far end that hangs up first still leaves the last one behind.
  const measure = async (session: Session) => {
    const deadline = Date.now() + config.waitSeconds * 1000;
    while (!session.isEstablished()) {
      if (finished || Date.now() > deadline) {
        return;
      }
      await sleep(200);
    }
    const connection = session.connection;
    if (connection === null) {
      await finish("failed", { cause: "established with no peer connection" });
      return;
    }
    const until = Date.now() + config.talkSeconds * 1000;
    while (Date.now() < until && !finished) {
      latest = await snapshot(connection);
      await sleep(1000);
    }
    if (!finished) {
      latest = await snapshot(connection);
      await report("measured", { snapshot: latest });
      session.terminate();
      await sleep(3000);
      await finish("measured");
    }
  };

  ua.on("connected", () => void report("connected"));
  ua.on("disconnected", () => void report("disconnected"));
  ua.on("registrationFailed", (data: { cause?: string; response?: { status_code?: number } }) => {
    void finish("registration_failed", { cause: data.cause ?? null, status: data.response?.status_code ?? null });
  });

  const registered = new Promise<void>((resolve) => ua.on("registered", () => resolve()));
  ua.on("newRTCSession", (data: { session: Session; originator: string }) => {
    void report("session", { direction: data.session.direction, originator: data.originator });
    void media(data.session).then(() => measure(data.session));
    if (data.originator === "remote" && config.action === "answer") {
      data.session.answer({
        mediaConstraints: { audio: true, video: false },
        pcConfig: peerConnectionConfig(config),
      });
    }
  });

  ua.start();
  await Promise.race([registered, sleep(config.waitSeconds * 1000)]);
  if (!ua.isRegistered()) {
    await finish("not_registered");
    return;
  }
  await report("registered", { expires: config.registerExpires });

  if (config.action === "call" && config.target !== null) {
    ua.call(config.target, {
      mediaConstraints: { audio: true, video: false },
      pcConfig: peerConnectionConfig(config),
      rtcOfferConstraints: { offerToReceiveAudio: true, offerToReceiveVideo: false },
    });
  }
  // Whatever the action, the page is done when the call is, or when nothing happened in time.
  await sleep((config.waitSeconds + config.talkSeconds + 10) * 1000);
  if (!finished) {
    state.current?.terminate();
    await finish(state.current === null ? "nothing_happened" : "timed_out");
  }
}

async function main() {
  try {
    const response = await fetch("/config.json");
    const config = parseConfig(await response.json());
    await report("loaded", { action: config.action, user: config.user });
    await run(config);
  } catch (error) {
    await report("done", { outcome: "error", message: String(error) });
  }
}

void main();
