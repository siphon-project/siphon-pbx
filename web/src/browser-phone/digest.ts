// A 401 from siphon-pbx carries one WWW-Authenticate per digest algorithm (SHA-256 and MD5, RFC 8760).
// JsSIP 3.13.9 computes MD5 only and its parser keeps only the LAST of those headers (a well-known header
// is stored with setHeader, which replaces), so with SHA-256 last it gives up and the browser never
// registers. RFC 7616 lets a client answer any challenge it supports, so this hands JsSIP the MD5 one.
//
// The hook is JsSIP's own socket interface (UA option `sockets`): a socket is what hands each received
// message to JsSIP before it is parsed, and it is a documented extension point, so nothing of JsSIP is
// patched, vendored or copied.

const AUTHENTICATE = /^(www-authenticate|proxy-authenticate)\s*:(.*)$/i;
const MD5_ALGORITHM = /(^|[\s,])algorithm\s*=\s*"?MD5"?(\s*(,|$))/i;
const ANY_ALGORITHM = /(^|[\s,])algorithm\s*=/i;

/** Whether a challenge header's value is one JsSIP can answer: MD5, named or by default (RFC 7616 §3.3). */
function isMd5(value: string): boolean {
  return MD5_ALGORITHM.test(value) || !ANY_ALGORITHM.test(value);
}

/**
 * The SIP message with, for each of WWW-Authenticate and Proxy-Authenticate that is present more than once,
 * only the MD5 challenges kept. A header with no MD5 challenge among its copies, and anything that is not a
 * text message, is returned as it came: nothing then is made up, and JsSIP refuses it as it always did.
 */
export function keepMd5Challenge(message: string): string {
  const lines = message.split("\r\n");
  const headerEnd = lines.indexOf("");
  const head = headerEnd === -1 ? lines : lines.slice(0, headerEnd);
  const names = ["www-authenticate", "proxy-authenticate"];
  const drop = new Set<number>();
  for (const name of names) {
    const copies = head
      .map((line, index) => ({ line, index, match: AUTHENTICATE.exec(line) }))
      .filter((entry) => entry.match !== null && entry.match[1]?.toLowerCase() === name);
    const md5 = copies.filter((entry) => isMd5(entry.match?.[2] ?? ""));
    if (copies.length > 1 && md5.length > 0) {
      for (const entry of copies) {
        if (!md5.includes(entry)) {
          drop.add(entry.index);
        }
      }
    }
  }
  if (drop.size === 0) {
    return message;
  }
  return lines.filter((_, index) => !drop.has(index)).join("\r\n");
}

/** The socket JsSIP is given in place of its WebSocket one: the same socket, with received text run through [`keepMd5Challenge`]. */
export interface MessageSocket {
  readonly url: string;
  via_transport: string;
  readonly sip_uri: string;
  connect(): void;
  disconnect(): void;
  send(message: string | ArrayBufferLike | Blob | ArrayBufferView): boolean;
  isConnected(): boolean;
  isConnecting(): boolean;
  onconnect: () => void;
  ondisconnect: (error: boolean, code?: number, reason?: string) => void;
  ondata: (data: unknown) => void;
}

export function md5ChallengeSocket(inner: MessageSocket): MessageSocket {
  return {
    get url() {
      return inner.url;
    },
    get via_transport() {
      return inner.via_transport;
    },
    set via_transport(value: string) {
      inner.via_transport = value;
    },
    get sip_uri() {
      return inner.sip_uri;
    },
    connect: () => inner.connect(),
    disconnect: () => inner.disconnect(),
    send: (message) => inner.send(message),
    isConnected: () => inner.isConnected(),
    isConnecting: () => inner.isConnecting(),
    set onconnect(handler: () => void) {
      inner.onconnect = handler;
    },
    set ondisconnect(handler: (error: boolean, code?: number, reason?: string) => void) {
      inner.ondisconnect = handler;
    },
    set ondata(handler: (data: unknown) => void) {
      inner.ondata = (data: unknown) => handler(typeof data === "string" ? keepMd5Challenge(data) : data);
    },
  } as MessageSocket;
}
