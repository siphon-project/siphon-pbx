import { afterEach, describe, expect, it, vi } from "vitest";
import { ApiError, api, whenUnauthorized } from "./client";
import templateFixture from "./default-flow-template.fixture.json";
import iceServersFixture from "./ice-servers.fixture.json";
import arnaconFixture from "./arnacon.fixture.json";
import teamsFixture from "./teams.fixture.json";
import whatsappFixture from "./whatsapp.fixture.json";
import originsFixture from "./websocket-origins.fixture.json";
import type { Prompt } from "./types";

const prompt: Prompt = {
  id: "7d1c3e9a-5b2f-4c8d-9e6a-1f0b2c3d4e5f",
  name: "Welcome",
  duration_ms: 3000,
  sample_rate: 8000,
  channels: 1,
  size_bytes: 48_044,
  created_at: "2026-09-14T09:00:00Z",
};

afterEach(() => {
  vi.unstubAllGlobals();
});

/** Answer every request with `status`, the API's error body, and `headers`. */
function answer(status: number, code: string, headers: Record<string, string> = {}) {
  vi.stubGlobal(
    "fetch",
    vi.fn(
      async () =>
        new Response(JSON.stringify({ error: { code, message: `refused with ${code}` } }), {
          status,
          headers: { "Content-Type": "application/json", ...headers },
        }),
    ),
  );
}

async function failure(request: Promise<unknown>): Promise<unknown> {
  return request.then(
    () => null,
    (error: unknown) => error,
  );
}

describe("the prompts API", () => {
  it("replaces a prompt's audio with the file as the raw WAV body, answering the updated prompt", async () => {
    const fetch = vi.fn<(url: string, init: RequestInit) => Promise<Response>>(
      async () => new Response(JSON.stringify(prompt), { status: 200 }),
    );
    vi.stubGlobal("fetch", fetch);
    const file = new Blob([new Uint8Array([0x52, 0x49, 0x46, 0x46])], { type: "audio/wav" });

    await expect(api.prompts.replaceAudio(prompt.id, file)).resolves.toEqual(prompt);

    expect(fetch).toHaveBeenCalledTimes(1);
    expect(fetch).toHaveBeenCalledWith(`/api/v1/prompts/${prompt.id}/audio`, {
      method: "PUT",
      headers: { "X-Requested-With": "siphon-pbx", "Content-Type": "audio/wav" },
      body: file,
      credentials: "same-origin",
    });
  });
});

describe("an error answer", () => {
  it("carries the seconds Retry-After says to wait, and a 429 signs nobody out", async () => {
    const signedOut = vi.fn();
    whenUnauthorized(signedOut);
    answer(429, "second_factor_locked", { "Retry-After": "840" });
    const refused = await failure(api.completeSignIn("00ff", { code: "123456" }));
    expect(refused).toBeInstanceOf(ApiError);
    expect(refused).toMatchObject({ status: 429, code: "second_factor_locked", retryAfterSeconds: 840 });
    expect(signedOut).not.toHaveBeenCalled();
  });

  it("carries no wait without the header, or with anything but whole seconds in it", async () => {
    answer(403, "second_factor");
    expect(await failure(api.completeSignIn("00ff", { code: "123456" }))).toMatchObject({ retryAfterSeconds: null });
    answer(429, "second_factor_locked", { "Retry-After": "Wed, 14 Oct 2026 09:15:00 GMT" });
    expect(await failure(api.operator.completeSignIn("00ff", { recovery_code: "0a1b-2c3d-4e5f-6a7b" }))).toMatchObject({
      retryAfterSeconds: null,
    });
  });
});

describe("a refusal for want of a section", () => {
  // The message exactly as the server words it (crates/siphon-pbx-api/src/session.rs).
  const sent = "this needs an administrator of the organisation, or a permission group that grants trunks";
  const refuse = (code: string, message: string) =>
    vi.stubGlobal("fetch", vi.fn(async () => new Response(JSON.stringify({ error: { code, message } }), { status: 403 })));

  it("tells the member which section to ask an administrator for", async () => {
    refuse("section_required", sent);
    expect(await failure(api.trunks.list())).toMatchObject({ status: 403, code: "section_required", message: "Ask an administrator for trunks." });
  });

  it("leaves an admin_only refusal as the server worded it, since no group grants it", async () => {
    refuse("admin_only", "this needs an administrator of the organisation");
    expect(await failure(api.users.list())).toMatchObject({ status: 403, code: "admin_only", message: "this needs an administrator of the organisation" });
  });

  it("signs nobody out over it", async () => {
    const signedOut = vi.fn();
    whenUnauthorized(signedOut);
    refuse("section_required", sent);
    await failure(api.trunks.list());
    expect(signedOut).not.toHaveBeenCalled();
  });
});

describe("the permission groups API", () => {
  it("reads and writes the routes the server serves", async () => {
    const fetch = vi.fn<(url: string, init: RequestInit) => Promise<Response>>(async () => new Response("[]", { status: 200 }));
    vi.stubGlobal("fetch", fetch);
    await api.permissionGroups.sections();
    await api.permissionGroups.setMembers("g1", ["u1"]);
    await api.permissionGroups.update("g1", { name: "Reception", sections: ["queues"] });
    const calls = fetch.mock.calls.map(([url, init]) => `${init.method} ${url}`);
    expect(calls).toEqual([
      "GET /api/v1/permission-groups/sections",
      "PUT /api/v1/permission-groups/g1/members",
      "PUT /api/v1/permission-groups/g1",
    ]);
    expect(fetch.mock.calls[1]?.[1].body).toBe(JSON.stringify({ members: ["u1"] }));
  });
});

describe("the Arnacon API", () => {
  it("reads the connection the server emits, binds with the identity as the body and unbinds with a DELETE", async () => {
    // What the Rust server answered in its own test (crates/siphon-pbx-api/tests/api.rs), byte for byte.
    const fetch = vi.fn<(url: string, init: RequestInit) => Promise<Response>>(async (url, init) =>
      init.method === "DELETE"
        ? new Response(null, { status: 204 })
        : new Response(
            JSON.stringify(url.endsWith("/lines/201") ? arnaconFixture.organisation.lines[0] : arnaconFixture.organisation),
            { status: 200 },
          ),
    );
    vi.stubGlobal("fetch", fetch);

    const connection = await api.arnacon.get();
    expect(connection.domain).toBe("apps.example.com");
    expect(connection.lines.map((line) => line.extension)).toEqual(["201", "202"]);
    await expect(api.arnacon.bind("201", "alice.example.global")).resolves.toEqual({
      extension: "201",
      identity: "alice.example.global",
    });
    expect(fetch).toHaveBeenLastCalledWith("/api/v1/arnacon/lines/201", {
      method: "PUT",
      headers: { "X-Requested-With": "siphon-pbx", "Content-Type": "application/json" },
      body: JSON.stringify({ identity: "alice.example.global" }),
      credentials: "same-origin",
    });
    await api.arnacon.unbind("201");
    expect(fetch).toHaveBeenLastCalledWith("/api/v1/arnacon/lines/201", {
      method: "DELETE",
      headers: { "X-Requested-With": "siphon-pbx" },
      body: undefined,
      credentials: "same-origin",
    });
  });
});

describe("the Teams API", () => {
  it("reads the connection the server emits and binds with the number as the body", async () => {
    // What the Rust server answered in its own test (crates/siphon-pbx-api/tests/api.rs), byte for byte.
    const fetch = vi.fn<(url: string, init: RequestInit) => Promise<Response>>(
      async (url) =>
        new Response(
          JSON.stringify(url.endsWith("/lines/201") ? teamsFixture.organisation.lines[0] : teamsFixture.organisation),
          { status: 200 },
        ),
    );
    vi.stubGlobal("fetch", fetch);

    const connection = await api.teams.get();
    expect(connection.fqdn).toBe("office.sbc.example.com");
    expect(connection.lines.map((line) => line.extension)).toEqual(["201", "202"]);
    await expect(api.teams.bind("201", "+15550101")).resolves.toEqual({ extension: "201", number: "+15550101" });
    expect(fetch).toHaveBeenLastCalledWith("/api/v1/teams/lines/201", {
      method: "PUT",
      headers: { "X-Requested-With": "siphon-pbx", "Content-Type": "application/json" },
      body: JSON.stringify({ number: "+15550101" }),
      credentials: "same-origin",
    });
  });

  it("binds and unbinds a WhatsApp number at its own path, the plus escaped", async () => {
    const fetch = vi.fn<(url: string, init: RequestInit) => Promise<Response>>(
      async (url) =>
        new Response(
          JSON.stringify(url.endsWith("/whatsapp") ? whatsappFixture : whatsappFixture.numbers[0]),
          { status: 200 },
        ),
    );
    vi.stubGlobal("fetch", fetch);

    const connection = await api.whatsapp.get();
    expect(connection.numbers).toHaveLength(2);
    await expect(api.whatsapp.bind("+442079460120")).resolves.toEqual(whatsappFixture.numbers[0]);
    expect(fetch).toHaveBeenLastCalledWith("/api/v1/whatsapp/numbers/%2B442079460120", {
      method: "PUT",
      headers: { "X-Requested-With": "siphon-pbx", "Content-Type": "application/json" },
      body: JSON.stringify({}),
      credentials: "same-origin",
    });
    await api.whatsapp.bind("+442079460120", "meta-pw");
    expect(fetch).toHaveBeenLastCalledWith(
      "/api/v1/whatsapp/numbers/%2B442079460120",
      expect.objectContaining({ body: JSON.stringify({ password: "meta-pw" }) }),
    );
    await api.whatsapp.unbind("+442079460120");
    expect(fetch).toHaveBeenLastCalledWith(
      "/api/v1/whatsapp/numbers/%2B442079460120",
      expect.objectContaining({ method: "DELETE" }),
    );
  });

  it("clears an organisation's label with a DELETE at the operator address", async () => {
    const fetch = vi.fn<(url: string, init: RequestInit) => Promise<Response>>(
      async () => new Response(JSON.stringify({ teams_label: null }), { status: 200 }),
    );
    vi.stubGlobal("fetch", fetch);
    await api.operator.organisations.clearTeamsLabel("0f3a");
    expect(fetch).toHaveBeenCalledWith("/api/v1/operator/organisations/0f3a/teams-label", {
      method: "DELETE",
      headers: { "X-Requested-With": "siphon-pbx" },
      body: undefined,
      credentials: "same-origin",
    });
  });
});

describe("creating an organisation", () => {
  it("sends its dialling plan with it, and reads the built-in plans the form starts from", async () => {
    const fetch = vi.fn<(url: string, init: RequestInit) => Promise<Response>>(
      async () => new Response(JSON.stringify({}), { status: 200 }),
    );
    vi.stubGlobal("fetch", fetch);
    const dialling_plan = {
      country_code: "31",
      national_prefix: "0",
      international_prefix: "00",
      emergency_numbers: ["112"],
      premium_prefixes: [],
      extension_digits: 6,
    };
    await api.operator.organisations.create({ name: "Example Office", time_zone: "Europe/Amsterdam", dialling_plan });
    expect(fetch).toHaveBeenCalledWith("/api/v1/operator/organisations", {
      method: "POST",
      headers: { "X-Requested-With": "siphon-pbx", "Content-Type": "application/json" },
      body: JSON.stringify({ name: "Example Office", time_zone: "Europe/Amsterdam", dialling_plan }),
      credentials: "same-origin",
    });
    await api.operator.diallingPlans();
    expect(fetch.mock.calls[1]?.[0]).toBe("/api/v1/operator/dialling-plans");
    await api.organisation.diallingPlans();
    expect(fetch.mock.calls[2]?.[0]).toBe("/api/v1/organisation/dialling-plans");
  });
});

describe("the default-flow template API", () => {
  const respond = (status: number, body: unknown) =>
    vi.fn<(url: string, init: RequestInit) => Promise<Response>>(
      async () =>
        status === 204
          ? new Response(null, { status })
          : new Response(JSON.stringify(body), { status, headers: { "Content-Type": "application/json" } }),
    );

  it("reads the template the server emitted", async () => {
    vi.stubGlobal("fetch", respond(200, templateFixture.template));
    await expect(api.operator.voiceBot.template.get()).resolves.toEqual(templateFixture.template);
  });

  it("reads 404 as no template, and any other failure as an error", async () => {
    vi.stubGlobal("fetch", respond(404, { error: { code: "not_found", message: "default flow template not found" } }));
    await expect(api.operator.voiceBot.template.get()).resolves.toBeNull();
    vi.stubGlobal("fetch", respond(503, { error: { code: "unavailable", message: "later" } }));
    await expect(failure(api.operator.voiceBot.template.get())).resolves.toMatchObject({ status: 503 });
  });

  it("puts the organisation and flow, and keeps the refusal's reasons in the error body", async () => {
    const fetch = respond(422, templateFixture.refused);
    vi.stubGlobal("fetch", fetch);
    const error = await failure(api.operator.voiceBot.template.set("org-1", "flow-1"));
    expect(fetch).toHaveBeenCalledWith(
      "/api/v1/operator/voice-bot/default-flow-template",
      expect.objectContaining({ method: "PUT", body: JSON.stringify({ organisation_id: "org-1", flow_id: "flow-1" }) }),
    );
    expect(error).toBeInstanceOf(ApiError);
    expect((error as ApiError).code).toBe("template_refused");
    expect(((error as ApiError).body as typeof templateFixture.refused).error.reasons).toHaveLength(3);
  });

  it("clears the template with a DELETE", async () => {
    const fetch = respond(204, null);
    vi.stubGlobal("fetch", fetch);
    await api.operator.voiceBot.template.clear();
    expect(fetch).toHaveBeenCalledWith(
      "/api/v1/operator/voice-bot/default-flow-template",
      expect.objectContaining({ method: "DELETE" }),
    );
  });

  it("posts the replace with the confirmation the server requires and reads what it answered", async () => {
    const fetch = respond(200, templateFixture.replaced);
    vi.stubGlobal("fetch", fetch);
    await expect(api.operator.organisations.replaceDefaultFlow("org-1")).resolves.toEqual(templateFixture.replaced);
    expect(fetch).toHaveBeenCalledWith(
      "/api/v1/operator/organisations/org-1/default-flow/replace",
      expect.objectContaining({ method: "POST", body: JSON.stringify({ confirm: true }) }),
    );
  });

  it("reads the flow that takes an organisation's catch-all from its claims", async () => {
    const fetch = respond(200, templateFixture.claims);
    vi.stubGlobal("fetch", fetch);
    const claims = await api.operator.organisations.claimed("org-1");
    expect(claims.catch_all?.flow_name).toBe("Every call to the voice bot");
    expect(fetch).toHaveBeenCalledWith("/api/v1/operator/organisations/org-1/numbers", expect.objectContaining({ method: "GET" }));
  });
});

describe("the ICE servers API", () => {
  it("reads the answer the server emitted from the signed-in user's own route", async () => {
    const fetch = vi.fn<(url: string, init: RequestInit) => Promise<Response>>(
      async () => new Response(JSON.stringify(iceServersFixture), { status: 200 }),
    );
    vi.stubGlobal("fetch", fetch);

    const answered = await api.iceServers();

    expect(fetch).toHaveBeenCalledTimes(1);
    expect(fetch.mock.calls[0]?.[0]).toBe("/api/v1/webrtc/ice-servers");
    expect(answered.ice_servers[0]?.urls[0]).toBe("turn:192.0.2.10:3478");
    expect(answered.ice_servers[0]?.username).toMatch(/^\d+:m-/);
  });

  it("reads and replaces the allowed web origins, as the organisation and as the operator", async () => {
    const fetch = vi.fn<(url: string, init: RequestInit) => Promise<Response>>(
      async () => new Response(JSON.stringify(originsFixture.listed), { status: 200 }),
    );
    vi.stubGlobal("fetch", fetch);
    const id = "00000000-0000-4000-8000-000000000001";

    await expect(api.websocketOrigins.get()).resolves.toEqual(originsFixture.listed);
    expect(fetch.mock.lastCall?.[0]).toBe("/api/v1/organisation/websocket-origins");

    await api.websocketOrigins.set(originsFixture.empty);
    expect(fetch).toHaveBeenLastCalledWith("/api/v1/organisation/websocket-origins", {
      method: "PUT",
      headers: { "X-Requested-With": "siphon-pbx", "Content-Type": "application/json" },
      body: JSON.stringify({ origins: [] }),
      credentials: "same-origin",
    });

    await api.operator.organisations.websocketOrigins(id);
    expect(fetch.mock.lastCall?.[0]).toBe(`/api/v1/operator/organisations/${id}/websocket-origins`);
    await api.operator.organisations.setWebsocketOrigins(id, originsFixture.listed);
    expect(fetch.mock.lastCall?.[0]).toBe(`/api/v1/operator/organisations/${id}/websocket-origins`);
    expect(fetch.mock.lastCall?.[1].method).toBe("PUT");
  });

  it("carries the server's refusal of an entry to the caller verbatim", async () => {
    const message = originsFixture.refused.error.message;
    vi.stubGlobal("fetch", vi.fn(async () => new Response(JSON.stringify(originsFixture.refused), { status: 422 })));
    const refused = await failure(api.websocketOrigins.set({ origins: ["https://shop.example.com/"] }));
    expect(refused).toBeInstanceOf(ApiError);
    expect((refused as ApiError).status).toBe(422);
    expect((refused as ApiError).message).toBe(message);
  });
});
