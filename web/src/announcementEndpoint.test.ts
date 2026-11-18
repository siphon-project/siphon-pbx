import { describe, expect, it } from "vitest";
import served from "./api/announcement-endpoints.fixture.json";
import type { AnnouncementEndpoint, AnnouncementEndpointTest, AnnouncementEndpointWithSecret } from "./api/types";
import {
  blankEndpointForm,
  endpointForm,
  endpointHost,
  endpointProblems,
  endpointSettings,
  needsSigningSecret,
  testSummary,
} from "./announcementEndpoint";

// The JSON the server serialisers wrote, pinned by the Rust test that writes this file.
const endpoints = served.endpoints as AnnouncementEndpoint[];
const created = served.created as AnnouncementEndpointWithSecret;
const plays = served.plays as AnnouncementEndpointTest;
const fails = served.fails as AnnouncementEndpointTest;
const unreachable = served.unreachable as AnnouncementEndpointTest;

describe("the form for an endpoint", () => {
  it("starts blank at the full context, and a stored endpoint starts from what the server read", () => {
    expect(blankEndpointForm().context).toBe("full");
    const stored = endpoints[0];
    if (!stored) throw new Error("the fixture has no endpoint");
    expect(stored.has_signing_secret).toBe(true);
    expect(endpointForm(stored)).toEqual({ name: stored.name, url: stored.url, context: stored.context });
    expect(JSON.stringify(stored)).not.toContain("bearer_token");
    expect(JSON.stringify(stored)).not.toContain('"signing_secret"');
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

describe("what is sent", () => {
  const base = { ...blankEndpointForm(), name: "Weather", url: "https://announcements.example.com/audio" };

  it("carries no credential: the signing secret is the server's to make", () => {
    expect(Object.keys(endpointSettings(base)).sort()).toEqual(["context", "name", "url"]);
  });

  it("always sends the context, so the same value is no change", () => {
    expect(endpointSettings({ ...base, context: "none" }).context).toBe("none");
  });
});

describe("the signing secret", () => {
  it("comes back once, with the endpoint it was made for, as the server wrote it", () => {
    expect(created.signing_secret).toMatch(/^[0-9a-f]{64}$/);
    expect(created.has_signing_secret).toBe(true);
    // Every read of the same endpoint says only whether it has one.
    for (const endpoint of endpoints) expect("signing_secret" in endpoint).toBe(false);
  });

  it("is missing on an endpoint that predates signing, which then needs one made, beside one that has it", () => {
    const [with_secret, without] = endpoints;
    if (!with_secret || !without) throw new Error("the fixture has two endpoints");
    expect(needsSigningSecret(with_secret)).toBe(false);
    expect(needsSigningSecret(without)).toBe(true);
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
