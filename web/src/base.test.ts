import { afterEach, describe, expect, it, vi } from "vitest";
import { api } from "./api/client";
import { appPath, appUrl, baseOf, currentBase } from "./base";
import { match } from "./router";
import { brandAssetUrl } from "./brand";
import { oidcStartUrl } from "./oidc";

afterEach(() => {
  vi.unstubAllGlobals();
});

/** A page at `path` whose `<base>` is `base`, as the server writes it under a proxy's path prefix, or with no
 *  `<base>` at all (`null`), as at the root. `baseURI` is what a browser reports: the base when there is one,
 *  the page's own URL when there is none. */
function page(path: string, base: string | null) {
  const url = `https://example.com${path}`;
  vi.stubGlobal("document", {
    URL: url,
    baseURI: base === null ? url : `https://example.com${base}`,
    querySelector: (selector: string) =>
      selector === "base" && base !== null ? { getAttribute: (name: string) => (name === "href" ? base : null) } : null,
  });
}

/** A page whose `<base>` is `base`, as the server writes it under a proxy's path prefix; `/` is the root, which
 *  the server writes no `<base>` for. */
function pageAt(base: string) {
  page(base, base === "/" ? null : base);
}

describe("baseOf", () => {
  it("is the path of the base, always ending in a slash", () => {
    expect(baseOf("https://example.com/")).toBe("/");
    expect(baseOf("https://example.com/pbx/")).toBe("/pbx/");
    expect(baseOf("https://example.com/pbx")).toBe("/pbx/");
  });

  it("is the root with no document", () => {
    expect(currentBase()).toBe("/");
  });
});

describe("currentBase", () => {
  it("is the root on a deep page served at the root, whatever the address bar says", () => {
    // Served at the root the page has no <base>, so the browser's baseURI is the page's own URL. Reading the base
    // from it made /organisations the base, and the next link doubled it.
    page("/organisations", null);
    expect(currentBase()).toBe("/");
    page("/organisations/7d1c3e9a-5b2f-4c8d-9e6a-1f0b2c3d4e5f/numbers", null);
    expect(currentBase()).toBe("/");
    expect(appUrl("/organisations/7d1c")).toBe("/organisations/7d1c");
    expect(appUrl("/api/v1/status")).toBe("/api/v1/status");
  });

  it("is the <base> the server wrote under a prefix, on a deep page too", () => {
    page("/pbx/organisations/7d1c3e9a-5b2f-4c8d-9e6a-1f0b2c3d4e5f", "/pbx/");
    expect(currentBase()).toBe("/pbx/");
    expect(appUrl("/organisations/7d1c")).toBe("/pbx/organisations/7d1c");
    expect(appPath("/pbx/organisations/7d1c")).toBe("/organisations/7d1c");
    page("/api/cores/0f3c/pbx/flows/3", "/api/cores/0f3c/pbx/");
    expect(currentBase()).toBe("/api/cores/0f3c/pbx/");
  });
});

describe("appUrl and appPath", () => {
  it("are the identity at the root", () => {
    expect(appUrl("/api/v1/status", "/")).toBe("/api/v1/status");
    expect(appPath("/flows/3", "/")).toBe("/flows/3");
  });

  it("put a root path under the base and take it off again", () => {
    expect(appUrl("/api/v1/status", "/pbx/")).toBe("/pbx/api/v1/status");
    expect(appUrl("/flows/3?tab=a#b", "/pbx/")).toBe("/pbx/flows/3?tab=a#b");
    expect(appUrl("/", "/pbx/")).toBe("/pbx/");
    expect(appPath("/pbx/flows/3", "/pbx/")).toBe("/flows/3");
    expect(appPath("/pbx/", "/pbx/")).toBe("/");
    expect(appPath("/pbx", "/pbx/")).toBe("/");
    // A path outside the base is not ours to change, and a sibling that shares its first letters is not under it.
    expect(appPath("/other/flows/3", "/pbx/")).toBe("/other/flows/3");
    expect(appPath("/pbxy/flows", "/pbx/")).toBe("/pbxy/flows");
  });

  it("leave an address that is not a root path alone", () => {
    expect(appUrl("https://idp.example.com/x", "/pbx/")).toBe("https://idp.example.com/x");
    expect(appUrl("//idp.example.com/x", "/pbx/")).toBe("//idp.example.com/x");
    expect(appUrl("relative/x", "/pbx/")).toBe("relative/x");
  });

  it("make a deep link under the base resolve to its page", () => {
    const route = appPath("/api/cores/0f3c/pbx/flows/3", "/api/cores/0f3c/pbx/");
    expect(route).toBe("/flows/3");
    expect(match("/flows/:id", route)).toEqual({ id: "3" });
  });
});

describe("under a base of /pbx/", () => {
  it("sends every API request to /pbx/api/...", async () => {
    pageAt("/pbx/");
    const fetch = vi.fn<(url: string, init: RequestInit) => Promise<Response>>(async () => new Response("[]", { status: 200 }));
    vi.stubGlobal("fetch", fetch);
    await api.status().catch(() => undefined);
    await api.flows.list();
    const urls = fetch.mock.calls.map(([url]) => url);
    expect(urls.length).toBeGreaterThan(1);
    for (const url of urls) expect(url).toMatch(/^\/pbx\/api\/v1\//);
  });

  it("puts every URL the API hands out for the browser to open under it", () => {
    pageAt("/pbx/");
    const id = "7d1c3e9a-5b2f-4c8d-9e6a-1f0b2c3d4e5f";
    const urls = [
      api.brandMarkUrl(3),
      api.operator.voiceBot.noticeUrl,
      api.prompts.audioUrl(id),
      api.recordings.audioUrl(id, 1),
      api.recordings.fileUrl(id),
      api.captures.pcapUrl(id),
      api.operator.captures.pcapUrl(id),
      brandAssetUrl("mark", 2),
      oidcStartUrl("/flows"),
    ];
    for (const url of urls) expect(url).toMatch(/^\/pbx\/api\/v1\//);
  });

  it("is the same as today where the page has no base", () => {
    pageAt("/");
    expect(api.brandMarkUrl(3)).toBe("/api/v1/brand/mark?r=3");
    expect(brandAssetUrl("mark", 2)).toBe("/api/v1/brand/mark?r=2");
    expect(oidcStartUrl("/flows")).toBe("/api/v1/session/oidc/start?return=%2Fflows");
  });
});
