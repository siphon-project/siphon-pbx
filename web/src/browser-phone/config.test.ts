import { describe, expect, it } from "vitest";
import {
  ConfigError,
  IDLE_MARGIN_SECONDS,
  WEBSOCKET_IDLE_SECONDS,
  longestSilenceSeconds,
  parseConfig,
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
