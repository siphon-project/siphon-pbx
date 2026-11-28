import { describe, expect, it } from "vitest";
import { keepMd5Challenge, md5ChallengeSocket, type MessageSocket } from "./digest";

const nonce = 'realm="sip.example.test", nonce="abc", qop="auth"';
const sha256 = `WWW-Authenticate: Digest ${nonce}, algorithm=SHA-256`;
const md5 = `WWW-Authenticate: Digest ${nonce}, algorithm=MD5`;

function unauthorised(...challenges: string[]): string {
  return ["SIP/2.0 401 Unauthorized", "Via: SIP/2.0/WSS a.invalid;branch=z9hG4bK1", ...challenges, "Content-Length: 0", "", ""].join("\r\n");
}

describe("keepMd5Challenge", () => {
  it("keeps the MD5 challenge when SHA-256 comes first", () => {
    expect(keepMd5Challenge(unauthorised(sha256, md5))).toBe(unauthorised(md5));
  });

  it("keeps the MD5 challenge when SHA-256 comes last", () => {
    expect(keepMd5Challenge(unauthorised(md5, sha256))).toBe(unauthorised(md5));
  });

  it("leaves a single MD5 challenge as it came (the control)", () => {
    const message = unauthorised(md5);
    expect(keepMd5Challenge(message)).toBe(message);
  });

  it("leaves a single SHA-256 challenge as it came, so JsSIP refuses it as before", () => {
    const message = unauthorised(sha256);
    expect(keepMd5Challenge(message)).toBe(message);
  });

  it("treats a challenge with no algorithm as MD5 (RFC 7616 3.3)", () => {
    const bare = `WWW-Authenticate: Digest ${nonce}`;
    expect(keepMd5Challenge(unauthorised(sha256, bare))).toBe(unauthorised(bare));
  });

  it("does not touch a body that happens to look like a header", () => {
    const message = `${unauthorised(sha256, md5).slice(0, -2)}\r\n${sha256}\r\n`;
    expect(keepMd5Challenge(message)).toContain(`\r\n\r\n${sha256}\r\n`);
  });

  it("filters Proxy-Authenticate the same way", () => {
    const proxy = (algorithm: string) => `Proxy-Authenticate: Digest ${nonce}, algorithm=${algorithm}`;
    expect(keepMd5Challenge(unauthorised(proxy("SHA-256"), proxy("MD5")))).toBe(unauthorised(proxy("MD5")));
  });
});

describe("md5ChallengeSocket", () => {
  it("hands JsSIP the filtered message and passes everything else through", () => {
    let installed: ((data: unknown) => void) | undefined;
    const inner = {
      url: "wss://pbx.example.test/sip",
      via_transport: "WSS",
      sip_uri: "sip:pbx.example.test;transport=ws",
      connect: () => undefined,
      disconnect: () => undefined,
      send: () => true,
      isConnected: () => true,
      isConnecting: () => false,
      onconnect: () => undefined,
      ondisconnect: () => undefined,
      set ondata(handler: (data: unknown) => void) {
        installed = handler;
      },
    } as unknown as MessageSocket;
    const received: unknown[] = [];
    md5ChallengeSocket(inner).ondata = (data) => received.push(data);
    installed?.(unauthorised(sha256, md5));
    installed?.(new ArrayBuffer(2));
    expect(received[0]).toBe(unauthorised(md5));
    expect(received[1]).toBeInstanceOf(ArrayBuffer);
  });
});
