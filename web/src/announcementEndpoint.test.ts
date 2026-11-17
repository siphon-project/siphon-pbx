import { describe, expect, it } from "vitest";
import served from "./api/announcement-endpoints.fixture.json";
import type { AnnouncementEndpoint, AnnouncementEndpointTest } from "./api/types";
import {
  blankEndpointForm,
  endpointForm,
  endpointHost,
  endpointProblems,
  endpointSettings,
  testSummary,
} from "./announcementEndpoint";

// The JSON the server serialisers wrote, pinned by the Rust test that writes this file.
const endpoints = served.endpoints as AnnouncementEndpoint[];
const plays = served.plays as AnnouncementEndpointTest;
const fails = served.fails as AnnouncementEndpointTest;
const unreachable = served.unreachable as AnnouncementEndpointTest;

describe("the form for an endpoint", () => {
  it("starts blank at the full context, and a stored endpoint starts without its token", () => {
    expect(blankEndpointForm().context).toBe("full");
    const stored = endpoints[0];
    if (!stored) throw new Error("the fixture has no endpoint");
    expect(stored.has_token).toBe(true);
    expect(endpointForm(stored)).toEqual({
      name: stored.name,
      url: stored.url,
      token: "",
      clearToken: false,
      context: stored.context,
    });
    expect(JSON.stringify(stored)).not.toContain("bearer_token");
  });
});

describe("what an endpoint form says is wrong", () => {
  const ok = { ...blankEndpointForm(), name: "Weather", url: "https://announcements.example.com/audio" };

  it("accepts an https address, which is the control for every refusal below", () => {
    expect(endpointProblems(ok)).toEqual([]);
  });

  it("refuses an empty name, an empty address, http and an address with a user name in it", () => {
    expect(endpointProblems({ ...ok, name: " " })[0]).toContain("name");
    expect(endpointProblems({ ...ok, url: "" })[0]).toContain("address");
    expect(endpointProblems({ ...ok, url: "http://announcements.example.com/audio" })[0]).toContain("https");
    expect(endpointProblems({ ...ok, url: "https://user:pass@announcements.example.com/" })[0]).toContain(
      "user name",
    );
    expect(endpointProblems({ ...ok, name: "x".repeat(81) })[0]).toContain("80");
  });

  it("reads the host off an https address", () => {
    expect(endpointHost("https://announcements.example.com:8443/audio?x=1")).toBe("announcements.example.com");
    expect(endpointHost("http://announcements.example.com")).toBeNull();
  });
});

describe("what is sent for the token", () => {
  const base = { ...blankEndpointForm(), name: "Weather", url: "https://announcements.example.com/audio" };

  it("leaves it out to keep the stored one, sends null to remove it and a string to replace it", () => {
    expect("bearer_token" in endpointSettings(base)).toBe(false);
    expect(endpointSettings({ ...base, clearToken: true }).bearer_token).toBeNull();
    expect(endpointSettings({ ...base, token: "new-token" }).bearer_token).toBe("new-token");
    // Typing a token while "remove" is ticked replaces rather than removes.
    expect(endpointSettings({ ...base, token: "new-token", clearToken: true }).bearer_token).toBe("new-token");
  });

  it("always sends the context, so the same value is no change", () => {
    expect(endpointSettings({ ...base, context: "none" }).context).toBe("none");
  });
});

describe("what a test says", () => {
  it("says what played, from the server's own outcome", () => {
    expect(testSummary(plays)).toBe("Plays: 1.5 s, 8000 Hz, mono.");
  });

  it("says why it did not, and what the endpoint answered when it did", () => {
    expect(testSummary(fails)).toBe("Does not play (it answered 500): the endpoint answered 500");
    expect(testSummary(unreachable)).toBe("Does not play: could not reach announcements.example.com");
  });
});
