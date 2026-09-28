import { describe, expect, it } from "vitest";
import {
  endpointHost,
  isLoopback,
  isProtected,
  MIN_SECRET_LENGTH,
  voiceBotForm,
  voiceBotProblems,
  voiceBotSettings,
} from "./voiceBot";

describe("a voice-bot endpoint", () => {
  it("reads the host out of every address shape the server accepts", () => {
    expect(endpointHost("wss://bot.example.com/stream")).toBe("bot.example.com");
    expect(endpointHost("ws://127.0.0.1:9001/stream")).toBe("127.0.0.1");
    expect(endpointHost("ws://[::1]:9001")).toBe("[::1]");
    expect(endpointHost("  WSS://Bot.Example.com  ")).toBe("Bot.Example.com");
    expect(endpointHost("bot.example.com")).toBeNull();
    expect(endpointHost("wss://")).toBeNull();
  });

  it("treats a loopback address as loopback and a name as a name", () => {
    expect(isLoopback("127.0.0.1")).toBe(true);
    expect(isLoopback("127.1.2.3")).toBe(true);
    expect(isLoopback("[::1]")).toBe(true);
    expect(isLoopback("::1")).toBe(true);
    expect(isLoopback("192.0.2.7")).toBe(false);
    // However it usually resolves, a name is not an address.
    expect(isLoopback("localhost")).toBe(false);
  });

  it("lets a caller's voice cross TLS or loopback and nothing else", () => {
    expect(isProtected("wss://bot.example.com/stream")).toBe(true);
    expect(isProtected("ws://127.0.0.1:9001/stream")).toBe(true);
    expect(isProtected("ws://[::1]:9001")).toBe(true);
    expect(isProtected("ws://bot.example.com/stream")).toBe(false);
    expect(isProtected("ws://192.0.2.7:9001")).toBe(false);
    expect(isProtected("ws://localhost:9001")).toBe(false);
  });

  it("refuses a plain address that is not loopback, and says why in terms of the caller", () => {
    // The same rule the server holds in Rust and in a database constraint. Said here so an
    // administrator reads it while typing rather than after submitting.
    const problems = voiceBotProblems({ endpoint: "ws://bot.example.com/s", secret: "a-long-enough-secret" }, false);
    expect(problems.join(" ")).toContain("clear text");
    // The control: the same address over TLS raises nothing.
    expect(voiceBotProblems({ endpoint: "wss://bot.example.com/s", secret: "a-long-enough-secret" }, false)).toEqual(
      [],
    );
  });

  it("refuses what the media engine would choke on", () => {
    const withBraces = voiceBotProblems(
      { endpoint: "ws://127.0.0.1:9001/{callid}", secret: "a-long-enough-secret" },
      false,
    );
    expect(withBraces.join(" ")).toContain("placeholder");
    const withQuery = voiceBotProblems(
      { endpoint: "ws://127.0.0.1:9001/s?call=1", secret: "a-long-enough-secret" },
      false,
    );
    expect(withQuery.join(" ")).toContain("query string");
    const withCredentials = voiceBotProblems(
      { endpoint: "ws://user:pass@127.0.0.1:9001/s", secret: "a-long-enough-secret" },
      false,
    );
    expect(withCredentials.join(" ")).toContain("no user name");
  });

  it("needs a secret the first time and keeps the stored one afterwards", () => {
    const endpoint = "wss://bot.example.com/stream";
    // Nothing stored and none given: a report could then come from anybody.
    expect(voiceBotProblems({ endpoint, secret: "" }, false).join(" ")).toContain("the secret the bot will present");
    // One already stored: a blank field leaves it alone.
    expect(voiceBotProblems({ endpoint, secret: "" }, true)).toEqual([]);
    expect(voiceBotSettings({ endpoint, secret: "" }).secret).toBeNull();
    expect(voiceBotSettings({ endpoint, secret: "  a-long-enough-secret  " }).secret).toBe("a-long-enough-secret");
  });

  it("refuses a secret too short to be worth checking, and one with a space in it", () => {
    const endpoint = "wss://bot.example.com/stream";
    expect(voiceBotProblems({ endpoint, secret: "short" }, false).join(" ")).toContain(
      `at least ${MIN_SECRET_LENGTH}`,
    );
    expect(voiceBotProblems({ endpoint, secret: "two secrets pasted together" }, false).join(" ")).toContain(
      "cannot hold spaces",
    );
  });

  it("starts from the stored endpoint with the secret blank, because it never comes back", () => {
    const form = voiceBotForm({
      endpoint: "wss://bot.example.com/stream",
      endpoint_host: "bot.example.com",
      is_protected: true,
      has_secret: true,
      created_at: "2026-09-28T00:00:00Z",
      updated_at: "2026-09-28T00:00:00Z",
    });
    expect(form.endpoint).toBe("wss://bot.example.com/stream");
    expect(form.secret).toBe("");
    expect(voiceBotForm(null)).toEqual({ endpoint: "", secret: "" });
  });
});
