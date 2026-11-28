import { describe, expect, it } from "vitest";
import iceServersFixture from "../api/ice-servers.fixture.json";
import {
  ConfigError,
  IDLE_MARGIN_SECONDS,
  WEBSOCKET_IDLE_SECONDS,
  iceServersFrom,
  longestSilenceSeconds,
  WEB_CALL_TOKEN_HEADER,
  parseConfig,
  peerConnectionConfig,
  webCallHeaders,
} from "./config";

const base = {
  server: "wss://office.example.com/sip",
  realm: "sip.office.example.com",
  user: "202",
  password: "secret",
  action: "answer",
};

describe("the browser phone's configuration", () => {
  it("defaults a registration to one that is refreshed well inside the idle close", () => {
    const config = parseConfig(base);
    expect(config.registerExpires).toBe(120);
    expect(longestSilenceSeconds(config.registerExpires)).toBeLessThanOrEqual(
      WEBSOCKET_IDLE_SECONDS - IDLE_MARGIN_SECONDS,
    );
  });

  it("refuses a registration long enough to leave the connection silent until siphon-sip closes it", () => {
    // JsSIP's own default is 600 s, which refreshes between 300 s and 568 s: exactly the window in
    // which a 300 s idle close has already happened. It is the control for the 120 s above.
    for (const registerExpires of [300, 600]) {
      expect(() => parseConfig({ ...base, register_expires: registerExpires })).toThrow(ConfigError);
    }
    expect(() => parseConfig({ ...base, register_expires: 100 })).not.toThrow();
  });

  it("measures how long JsSIP can stay silent the way Registrator.js schedules the refresh", () => {
    // timeout = expires/2 + random(0, expires/2 - 32) seconds, so at most expires - 32 above 64 s.
    expect(longestSilenceSeconds(120)).toBe(88);
    expect(longestSilenceSeconds(600)).toBe(568);
    // At or under 64 s the refresh is `expires - 5` s.
    expect(longestSilenceSeconds(60)).toBe(55);
  });

  it("needs a target to call and takes no target to answer", () => {
    expect(() => parseConfig({ ...base, action: "call" })).toThrow(ConfigError);
    expect(parseConfig({ ...base, action: "call", target: "sip:201@sip.office.example.com" }).target).toBe(
      "sip:201@sip.office.example.com",
    );
    expect(parseConfig({ ...base, action: "answer" }).target).toBeNull();
  });

  it("refuses what is not a configuration rather than guessing at it", () => {
    for (const raw of [null, [], "register", 1]) {
      expect(() => parseConfig(raw)).toThrow(ConfigError);
    }
    expect(() => parseConfig({ ...base, action: "hold" })).toThrow(ConfigError);
    expect(() => parseConfig({ ...base, action: "register" })).toThrow(ConfigError);
    expect(() => parseConfig({ ...base, user: "" })).toThrow(ConfigError);
    expect(() => parseConfig({ ...base, talk_seconds: -1 })).toThrow(ConfigError);
    expect(() => parseConfig({ ...base, talk_seconds: "6" })).toThrow(ConfigError);
  });
});

describe("the ICE servers a call gathers candidates from", () => {
  it("has none and gathers every kind of candidate unless told otherwise", () => {
    const config = parseConfig(base);
    expect(config.iceServers).toEqual([]);
    expect(config.iceTransportPolicy).toBe("all");
    expect(peerConnectionConfig(config)).toEqual({ iceServers: [], iceTransportPolicy: "all" });
  });

  it("reads what the API answered, which is JSON the server emitted (api/ice-servers.fixture.json)", () => {
    const servers = iceServersFrom(iceServersFixture);
    expect(servers).toHaveLength(1);
    expect(servers[0]?.urls).toEqual(["turn:192.0.2.10:3478", "turn:192.0.2.10:3478?transport=tcp"]);
    const config = parseConfig({
      ...base,
      ice_servers: iceServersFixture.ice_servers,
      ice_transport_policy: "relay",
    });
    expect(peerConnectionConfig(config)).toEqual({ iceServers: servers, iceTransportPolicy: "relay" });
  });

  it("refuses relay-only with nothing to relay through, and a server it cannot use", () => {
    expect(() => parseConfig({ ...base, ice_transport_policy: "relay" })).toThrow(ConfigError);
    // The same configuration with a server is the positive control.
    expect(() =>
      parseConfig({ ...base, ice_transport_policy: "relay", ice_servers: iceServersFixture.ice_servers }),
    ).not.toThrow();
    expect(() => parseConfig({ ...base, ice_transport_policy: "sometimes" })).toThrow(ConfigError);
    for (const broken of [
      { urls: [], username: "u", credential: "c" },
      { urls: ["turn:192.0.2.10"], username: "", credential: "c" },
      { urls: ["turn:192.0.2.10"], username: "u" },
      { urls: "turn:192.0.2.10", username: "u", credential: "c" },
      "turn:192.0.2.10",
    ]) {
      expect(() => parseConfig({ ...base, ice_servers: [broken] })).toThrow(ConfigError);
    }
    expect(() => parseConfig({ ...base, ice_servers: "turn:192.0.2.10" })).toThrow(ConfigError);
  });
});

describe("a web call", () => {
  const token = `swc_${"ab".repeat(32)}`;
  const web = {
    server: "wss://office.example.com/sip",
    action: "web-call",
    target: "sip:web-call@phones.office.example.com",
    token,
  };

  it("holds a token and a target and needs no account, because it never registers", () => {
    const config = parseConfig(web);
    expect(config.action).toBe("web-call");
    expect(config.token).toBe(token);
    expect(config.target).toBe("sip:web-call@phones.office.example.com");
    expect([config.user, config.password, config.realm]).toEqual(["", "", ""]);
    expect(config.sendToken).toBe(true);
  });

  it("puts the token in the header the API names, and nowhere else", () => {
    expect(WEB_CALL_TOKEN_HEADER).toBe("X-Siphon-Web-Call-Token");
    expect(webCallHeaders(parseConfig(web))).toEqual([`X-Siphon-Web-Call-Token: ${token}`]);
  });

  it("can place the same call with no token, as a stranger would", () => {
    const stranger = parseConfig({ ...web, send_token: false });
    expect(webCallHeaders(stranger)).toEqual([]);
    // The control: the same configuration with the token sent has the header.
    expect(webCallHeaders(parseConfig({ ...web, send_token: true }))).toHaveLength(1);
    expect(() => parseConfig({ ...web, send_token: "no" })).toThrow(ConfigError);
  });

  it("refuses a web call with no token, no target or a token that would break the header line", () => {
    expect(() => parseConfig({ ...web, token: undefined })).toThrow(ConfigError);
    expect(() => parseConfig({ ...web, target: undefined })).toThrow(ConfigError);
    expect(() => parseConfig({ ...web, token: "swc_a\r\nX-Other: 1" })).toThrow(ConfigError);
  });

  it("sends no token header for a call that registers, and still needs the account it registers with", () => {
    expect(webCallHeaders(parseConfig({ ...base, action: "call", target: "sip:201@sip.office.example.com", token }))).toEqual([]);
    expect(parseConfig({ ...base, action: "call", target: "sip:201@sip.office.example.com", token }).token).toBeNull();
    expect(() => parseConfig({ ...web, action: "call" })).toThrow(ConfigError);
  });
});
