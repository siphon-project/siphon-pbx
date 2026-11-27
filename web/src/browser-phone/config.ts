// What the end-to-end collector tells the browser phone to do, and the one rule about it that is
// not a preference: how long a registration may last.

/**
 * siphon-sip closes a WebSocket that has carried nothing for this long (deploy/e2e/browser.sh and
 * docs/architecture.md name the same figure). A browser that stays registered has to put a request on
 * the connection sooner than that, or it is silently gone and a call to it finds nobody.
 */
export const WEBSOCKET_IDLE_SECONDS = 300;

/**
 * JsSIP refreshes a registration at a random point in the second half of its expiry, up to
 * `expires - 32` seconds for any expiry over 64 (Registrator.js, 3.13.9). So the longest silence on the
 * connection is that, and it has to stay clear of [`WEBSOCKET_IDLE_SECONDS`] by a margin that covers a
 * slow answer and a retry.
 */
export function longestSilenceSeconds(registerExpires: number): number {
  return registerExpires > 64 ? registerExpires - 32 : registerExpires - 5;
}

/** The refresh must leave at least this much of the idle window spare. */
export const IDLE_MARGIN_SECONDS = 120;

export type Action = "call" | "answer";

export interface PhoneConfig {
  /** `wss://<organisation hostname>/sip`. */
  server: string;
  /** The SIP domain, the realm the extension's password is for. */
  realm: string;
  user: string;
  password: string;
  action: Action;
  /** The SIP URI to call, for `call`. */
  target: string | null;
  /** Seconds a registration lasts before JsSIP refreshes it. */
  registerExpires: number;
  /** Seconds to keep a call up once it is established, before the media is measured. */
  talkSeconds: number;
  /** Seconds to wait for something to happen (a call to arrive, an answer) before giving up. */
  waitSeconds: number;
}

export class ConfigError extends Error {}

function text(raw: Record<string, unknown>, name: string): string {
  const value = raw[name];
  if (typeof value !== "string" || value === "") {
    throw new ConfigError(`the phone's ${name} is missing`);
  }
  return value;
}

function seconds(raw: Record<string, unknown>, name: string, fallback: number): number {
  const value = raw[name];
  if (value === undefined) {
    return fallback;
  }
  if (typeof value !== "number" || !Number.isFinite(value) || value <= 0) {
    throw new ConfigError(`the phone's ${name} is not a positive number of seconds`);
  }
  return value;
}

export function parseConfig(raw: unknown): PhoneConfig {
  if (typeof raw !== "object" || raw === null || Array.isArray(raw)) {
    throw new ConfigError("the phone's configuration is not an object");
  }
  const fields = raw as Record<string, unknown>;
  const action = text(fields, "action");
  if (action !== "call" && action !== "answer") {
    throw new ConfigError(`the phone's action is ${action}, not call or answer`);
  }
  const target = typeof fields["target"] === "string" && fields["target"] !== "" ? fields["target"] : null;
  if (action === "call" && target === null) {
    throw new ConfigError("a call has no target");
  }
  const registerExpires = seconds(fields, "register_expires", 120);
  if (longestSilenceSeconds(registerExpires) > WEBSOCKET_IDLE_SECONDS - IDLE_MARGIN_SECONDS) {
    throw new ConfigError(
      `a registration of ${registerExpires} s can leave the connection silent for ` +
        `${longestSilenceSeconds(registerExpires)} s, too close to the ${WEBSOCKET_IDLE_SECONDS} s siphon-sip closes it at`,
    );
  }
  return {
    server: text(fields, "server"),
    realm: text(fields, "realm"),
    user: text(fields, "user"),
    password: text(fields, "password"),
    action,
    target,
    registerExpires,
    talkSeconds: seconds(fields, "talk_seconds", 6),
    waitSeconds: seconds(fields, "wait_seconds", 40),
  };
}
