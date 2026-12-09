import { describe, expect, it } from "vitest";
import {
  endpointHost,
  isLoopback,
  isProtected,
  MAX_NAME_LENGTH,
  MIN_SECRET_LENGTH,
  blankVoiceBotForm,
  instanceDomainProblem,
  instanceNetworkList,
  instanceNetworkProblem,
  prepareUrlProblem,
  voiceBotForm,
  voiceBotProblems,
  voiceBotSettings,
} from "./voiceBot";

/** A form that raises nothing, so a case can spoil one field at a time and the rest stay out of the way. */
const good = {
  ...blankVoiceBotForm(),
  name: "Assistant",
  endpoint: "wss://bot.example.com/stream",
  secret: "a-long-enough-secret",
};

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
    const problems = voiceBotProblems({ ...good, endpoint: "ws://bot.example.com/s" }, false);
    expect(problems.join(" ")).toContain("clear text");
    // The control: the same address over TLS raises nothing.
    expect(voiceBotProblems({ ...good, endpoint: "wss://bot.example.com/s" }, false)).toEqual([]);
  });

  it("leaves a plain address written out to the server once the operator names private networks", () => {
    const at = { ...good, endpoint: "ws://10.20.30.40:9001/s" };
    // The control: with nothing named, today's refusal.
    expect(voiceBotProblems(at, false).join(" ")).toContain("clear text");
    expect(voiceBotProblems(at, false, false).join(" ")).toContain("clear text");
    // Named: the address written out is the server's to check, IPv6 too.
    expect(voiceBotProblems(at, false, true)).toEqual([]);
    expect(voiceBotProblems({ ...good, endpoint: "ws://[fd12:3456::7]:9001/s" }, false, true)).toEqual([]);
    // A name is still refused here, and says why.
    const named = voiceBotProblems({ ...good, endpoint: "ws://bot.internal.example:9001/s" }, false, true);
    expect(named.join(" ")).toContain("not a name");
    expect(voiceBotProblems({ ...good, endpoint: "ws://localhost:9001/s" }, false, true).join(" ")).toContain(
      "not a name",
    );
    // TLS is unaffected either way.
    expect(voiceBotProblems({ ...good, endpoint: "wss://bot.example.com/s" }, false, true)).toEqual([]);
  });

  it("refuses what the media engine would choke on", () => {
    const withBraces = voiceBotProblems({ ...good, endpoint: "ws://127.0.0.1:9001/{callid}" }, false);
    expect(withBraces.join(" ")).toContain("placeholder");
    const withQuery = voiceBotProblems({ ...good, endpoint: "ws://127.0.0.1:9001/s?call=1" }, false);
    expect(withQuery.join(" ")).toContain("query string");
    const withCredentials = voiceBotProblems({ ...good, endpoint: "ws://user:pass@127.0.0.1:9001/s" }, false);
    expect(withCredentials.join(" ")).toContain("no user name");
  });

  it("needs a secret the first time and keeps the stored one afterwards", () => {
    // Nothing stored and none given: a report could then come from anybody.
    expect(voiceBotProblems({ ...good, secret: "" }, false).join(" ")).toContain("the secret the bot will present");
    // One already stored: a blank field leaves it alone.
    expect(voiceBotProblems({ ...good, secret: "" }, true)).toEqual([]);
    expect(voiceBotSettings({ ...good, secret: "" }).secret).toBeNull();
    expect(voiceBotSettings({ ...good, secret: "  a-long-enough-secret  " }).secret).toBe("a-long-enough-secret");
  });

  it("refuses a secret too short to be worth checking, and one with a space in it", () => {
    expect(voiceBotProblems({ ...good, secret: "short" }, false).join(" ")).toContain(`at least ${MIN_SECRET_LENGTH}`);
    expect(voiceBotProblems({ ...good, secret: "two secrets pasted together" }, false).join(" ")).toContain(
      "cannot hold spaces",
    );
  });

  it("starts from the stored name and endpoint with the secret blank, because it never comes back", () => {
    const form = voiceBotForm({
      id: "0b6c3f5e-2a4d-4e0f-9a4b-1c2d3e4f5a6b",
      name: "Assistant",
      kind: "endpoint",
      endpoint: "wss://bot.example.com/stream",
      endpoint_host: "bot.example.com",
      is_protected: true,
      has_secret: true,
      roles: [],
      context: "none",
      context_sends: "what the server says it sends",
      media: "engine_turns",
      media_describes: "what the server says it does",
      audio: {},
      created_at: "2026-09-28T00:00:00Z",
      updated_at: "2026-09-28T00:00:00Z",
    });
    expect(form.name).toBe("Assistant");
    expect(form.endpoint).toBe("wss://bot.example.com/stream");
    expect(form.secret).toBe("");
    expect(voiceBotForm(null)).toEqual(blankVoiceBotForm());
    // Blank means blank for both kinds, and `endpoint` is the kind a body naming none is.
    expect(blankVoiceBotForm()).toEqual({
      name: "",
      kind: "endpoint",
      endpoint: "",
      secret: "",
      languageModel: "",
      speechToText: "",
      localSpeechToText: "",
      voice: "",
      localVoice: "",
      // A new bot is told nothing about a call until someone chooses otherwise.
      context: "none",
      // And keeps the media treatment every bot had until someone chooses otherwise.
      media: "engine_turns",
      // And changes none of its preset's audio settings.
      audio: {},
      // And is told nothing before the call is answered, and may steer the connection nowhere.
      prepareUrl: "",
      instanceDomain: "",
      instanceNetwork: "",
    });
  });

  it("carries what the bot is told from the stored bot through to what is sent", () => {
    const stored = voiceBotForm({
      id: "0b6c3f5e-2a4d-4e0f-9a4b-1c2d3e4f5a6b",
      name: "Assistant",
      kind: "endpoint",
      endpoint: "wss://bot.example.com/stream",
      endpoint_host: "bot.example.com",
      is_protected: true,
      has_secret: true,
      roles: [],
      context: "full",
      context_sends: "what the server says it sends",
      media: "bot_turns",
      media_describes: "what the server says it does",
      audio: { echo_cancellation: false },
      created_at: "2026-09-28T00:00:00Z",
      updated_at: "2026-09-28T00:00:00Z",
    });
    expect(stored.context).toBe("full");
    expect(voiceBotSettings(stored).context).toBe("full");
    expect(voiceBotSettings({ ...stored, kind: "hosted" }).context).toBe("full");
    // Who runs the turns travels the same way, for both kinds.
    expect(stored.media).toBe("bot_turns");
    expect(voiceBotSettings(stored).media).toBe("bot_turns");
    expect(voiceBotSettings({ ...stored, kind: "hosted" }).media).toBe("bot_turns");
    // And so do the audio settings the bot changes, as a whole, for both kinds.
    expect(voiceBotSettings(stored).audio).toEqual({ echo_cancellation: false });
    expect(voiceBotSettings({ ...stored, kind: "hosted" }).audio).toEqual({ echo_cancellation: false });
    // A bot that changes none sends `{}`, which the server reads as no change from none.
    expect(voiceBotSettings({ ...stored, audio: {} }).audio).toEqual({});
  });
});

describe("a voice bot's name", () => {
  /** The name is what an author picks a bot out by in a flow's voice block, so an unnamed one is useless
   *  even when everything else about it is right. The server's `clean_name` refuses it too; this is so the
   *  refusal is read while typing. */
  it("is asked for before anything is sent, and asked for first", () => {
    const problems = voiceBotProblems({ ...good, name: "" }, false);
    expect(problems[0]).toContain("Give the bot a name");
    // The control that makes the refusal mean something: the same form with a name raises nothing at all,
    // so the message is about the name and not about some other field this form happens to get wrong.
    expect(voiceBotProblems(good, false)).toEqual([]);
  });

  it("is refused when it is only whitespace, which is not a name anybody can read", () => {
    expect(voiceBotProblems({ ...good, name: "   " }, false)[0]).toContain("Give the bot a name");
  });

  it("is sent trimmed, so a name pasted with a line ending is not a different name", () => {
    expect(voiceBotSettings({ ...good, name: "  After hours \n" }).name).toBe("After hours");
  });

  it("is refused past the ceiling the server holds, and accepted at it", () => {
    const atTheCeiling = "a".repeat(MAX_NAME_LENGTH);
    expect(voiceBotProblems({ ...good, name: atTheCeiling }, false)).toEqual([]);
    const overIt = voiceBotProblems({ ...good, name: `${atTheCeiling}a` }, false);
    expect(overIt.join(" ")).toContain(`at most ${MAX_NAME_LENGTH} characters`);
  });

  /** The server counts `chars()`, which is code points. Counting UTF-16 units instead would refuse a name
   *  of 80 astral characters that the server takes, and the administrator would have no way to tell why. */
  it("is counted the way the server counts it, so an astral character is one character", () => {
    const eighty = "🙂".repeat(MAX_NAME_LENGTH);
    expect([...eighty].length).toBe(MAX_NAME_LENGTH);
    expect(eighty.length).toBe(MAX_NAME_LENGTH * 2);
    expect(voiceBotProblems({ ...good, name: eighty }, false)).toEqual([]);
  });
});

describe("a voice bot's prepare URL", () => {
  it("is optional, and blank sends an empty string so a stored one is cleared", () => {
    expect(voiceBotProblems(good, false)).toEqual([]);
    expect(voiceBotSettings(good).prepare_url).toBe("");
    expect(voiceBotSettings(good).instance_domain).toBe("");
  });

  it("takes https anywhere, and plain http only to loopback or an address written out", () => {
    for (const accepted of [
      "https://bot.example.com/prepare",
      "https://bot.example.com:8443/prepare",
      "http://127.0.0.1:9001/prepare",
      "http://[::1]:9001/prepare",
      "http://10.1.2.3/prepare",
    ]) {
      expect(prepareUrlProblem(accepted), accepted).toBeNull();
    }
    for (const refused of [
      "http://bot.example.com/prepare",
      "ftp://bot.example.com/prepare",
      "bot.example.com/prepare",
      "https://",
      "https://user:pass@bot.example.com/prepare",
      "https://bot.example.com/prepare?token=1",
      "https://bot.example.com/prepare#part",
      "https://bot.example.com/pre pare",
      `https://bot.example.com/${"p".repeat(512)}`,
    ]) {
      expect(prepareUrlProblem(refused), refused).not.toBeNull();
    }
  });

  it("raises a problem on the form, and goes to the server trimmed", () => {
    expect(voiceBotProblems({ ...good, prepareUrl: "http://bot.example.com/p" }, false).join(" ")).toContain("https://");
    const sent = voiceBotSettings({ ...good, prepareUrl: "  https://bot.example.com/prepare \n" });
    expect(sent.prepare_url).toBe("https://bot.example.com/prepare");
  });

  it("is left out of what is sent for a bot this PBX runs, which the server refuses to give one", () => {
    const hosted = voiceBotSettings({
      ...good,
      kind: "hosted",
      prepareUrl: "https://bot.example.com/prepare",
      instanceDomain: "bots.example.com",
      instanceNetwork: "10.0.0.0/24",
    });
    expect(hosted.prepare_url).toBeUndefined();
    expect(hosted.instance_domain).toBeUndefined();
    expect(hosted.instance_network).toBeUndefined();
  });

  it("comes back into the form from the stored bot", () => {
    const form = voiceBotForm({
      id: "0b6c3f5e-2a4d-4e0f-9a4b-1c2d3e4f5a6b",
      name: "Assistant",
      kind: "endpoint",
      endpoint: "wss://bot.example.com/stream",
      endpoint_host: "bot.example.com",
      is_protected: true,
      has_secret: true,
      roles: [],
      context: "none",
      context_sends: "x",
      media: "engine_turns",
      media_describes: "x",
      audio: {},
      prepare_url: "https://bot.example.com/prepare",
      instance_domain: "bots.example.com",
      instance_network: ["10.0.0.0/24", "fd00:1::/64"],
      created_at: "2026-11-17T00:00:00Z",
      updated_at: "2026-11-17T00:00:00Z",
    });
    expect(form.prepareUrl).toBe("https://bot.example.com/prepare");
    expect(form.instanceDomain).toBe("bots.example.com");
    expect(form.instanceNetwork).toBe("10.0.0.0/24\nfd00:1::/64");
  });
});

describe("a voice bot's instance network", () => {
  it("takes one to eight networks of either family, split on commas and whitespace", () => {
    for (const accepted of ["", "10.0.0.0/24", "10.0.0.5", "fd00:1::/64", "10.0.0.0/24, 10.1.0.0/16\n fd00::/8"]) {
      expect(instanceNetworkProblem(accepted), accepted).toBeNull();
    }
    expect(instanceNetworkList(" 10.0.0.0/24,fd00::/8\n10.1.0.0/16 ")).toEqual([
      "10.0.0.0/24",
      "fd00::/8",
      "10.1.0.0/16",
    ]);
    for (const refused of ["bots.example.com", "10.0.0.0/24/8", "10.0.0/24", "10.0.0.0/x", "https://10.0.0.1"]) {
      expect(instanceNetworkProblem(refused), refused).not.toBeNull();
    }
    const nine = Array.from({ length: 9 }, (_, index) => `10.${index}.0.0/16`).join(",");
    expect(instanceNetworkProblem(nine)).toContain("at most 8");
    expect(instanceNetworkProblem(nine.split(",").slice(0, 8).join(","))).toBeNull();
  });

  it("raises a problem on the form and is sent as a list, empty to clear", () => {
    expect(voiceBotProblems({ ...good, instanceNetwork: "bots.example.com" }, false).join(" ")).toContain(
      "is not a network",
    );
    expect(voiceBotSettings({ ...good, instanceNetwork: " 10.0.0.0/24 ,fd00::/8 " }).instance_network).toEqual([
      "10.0.0.0/24",
      "fd00::/8",
    ]);
    expect(voiceBotSettings(good).instance_network).toEqual([]);
  });
});

describe("a voice bot's instance domain", () => {
  it("is a bare name of at least two labels", () => {
    for (const accepted of ["bots.example.com", "example.com", "Bots.Example.com", "xn--bcher-kva.example.com"]) {
      expect(instanceDomainProblem(accepted), accepted).toBeNull();
    }
    for (const refused of [
      "com",
      "*.bots.example.com",
      "https://bots.example.com",
      "bots.example.com:8443",
      "bots.example.com/path",
      ".bots.example.com",
      "bots.example.com.",
      "bots..example.com",
      "-bots.example.com",
      "192.0.2.7",
      "bots.example.123",
    ]) {
      expect(instanceDomainProblem(refused), refused).not.toBeNull();
    }
    expect(instanceDomainProblem("")).toBeNull();
  });

  it("raises a problem on the form and goes to the server trimmed", () => {
    expect(voiceBotProblems({ ...good, instanceDomain: "*.example.com" }, false).join(" ")).toContain("wildcard");
    expect(voiceBotSettings({ ...good, instanceDomain: " bots.example.com " }).instance_domain).toBe("bots.example.com");
  });
});
