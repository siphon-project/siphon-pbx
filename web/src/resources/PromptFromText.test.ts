import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { afterEach, describe, expect, it, vi } from "vitest";
import { api } from "../api/client";
import type { AiVoice, Prompt } from "../api/types";
import { Modal } from "../components/Modal";
import { PromptFromText, WhatLeavesTheMachine } from "./PromptFromText";

const prompt: Prompt = {
  id: "0b6c3f5e-2a4d-4e0f-9a4b-1c2d3e4f5a6b",
  name: "Greeting",
  duration_ms: 1500,
  sample_rate: 8000,
  channels: 1,
  size_bytes: 24_044,
  created_at: "2026-09-27T09:00:00Z",
};

const hostedVoice: AiVoice = {
  id: "5d0e7a3c-8b1f-4c2e-9d6a-7f8e9a0b1c2d",
  name: "Receptionist",
  provider_id: "a1b2c3d4-0000-0000-0000-000000000000",
  provider_name: "Speech",
  provider_kind: "cartesia",
  provider_hosting: "cloud",
  endpoint_host: "api.example.com",
  model: "sonic-3.6",
  voice: "db6b0ed5-d5d3-463d-ae85-518a07d3c2b4",
  created_at: "2026-09-27T09:00:00Z",
  updated_at: "2026-09-27T09:00:00Z",
};

/** The same voice on an endpoint the administrator says is their own hardware. */
const localVoice: AiVoice = {
  ...hostedVoice,
  provider_name: "Our own box",
  provider_hosting: "local",
  endpoint_host: "127.0.0.1",
};

afterEach(() => {
  vi.unstubAllGlobals();
});

describe("what the editor tells an administrator leaves the machine", () => {
  it("names the host the text goes to, and says the text is the only thing that goes", () => {
    const markup = renderToStaticMarkup(createElement(WhatLeavesTheMachine, { voice: hostedVoice }));
    expect(markup).toContain("api.example.com");
    expect(markup).toContain("the text above and nothing else");
    expect(markup).toContain("No call audio and no caller information is sent");
    // It must not overstate what has been built: a written prompt plays with no network.
    expect(markup).toContain("playing it needs no network at all");
  });

  it("says so of a local endpoint too, as the administrator's own declaration rather than as a fact", () => {
    const markup = renderToStaticMarkup(createElement(WhatLeavesTheMachine, { voice: localVoice }));
    expect(markup).toContain("127.0.0.1");
    expect(markup).toContain("which you have marked as your own hardware");
    // The hosted one carries no such claim, so the wording is the declaration and not boilerplate.
    expect(renderToStaticMarkup(createElement(WhatLeavesTheMachine, { voice: hostedVoice }))).not.toContain(
      "your own hardware",
    );
  });
});

describe("writing a prompt from text", () => {
  it("asks for a name, a voice and what it says, and offers to speak it", () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => new Response("[]", { status: 200 })),
    );
    const markup = renderToStaticMarkup(
      createElement(PromptFromText, { frame: Modal, onClose: () => undefined }),
    );
    expect(markup).toContain("Write a prompt");
    expect(markup).toContain("Name");
    expect(markup).toContain("Voice");
    expect(markup).toContain("What it says");
    expect(markup).toContain("<textarea");
    expect(markup).toContain("Speak");
    // Nothing can be spoken until a voice is chosen, so the action starts disabled.
    expect(markup).toMatch(/<button[^>]*disabled[^>]*>Speak<\/button>/);
  });

  it("rewrites an existing prompt without asking for a name again", () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => new Response("[]", { status: 200 })),
    );
    const markup = renderToStaticMarkup(
      createElement(PromptFromText, { prompt, frame: Modal, onClose: () => undefined }),
    );
    expect(markup).toContain("Rewrite");
    expect(markup).toContain("Greeting");
    expect(markup).toContain("Speak and replace");
    // It keeps its name, so everything that plays it plays the new audio.
    expect(markup).toContain("every flow, queue and voicemail box that plays it plays the new audio");
  });
});

describe("the calls the editor makes", () => {
  it("sends the voice and the text as JSON, with the name in the query string like an upload's", async () => {
    const fetch = vi.fn<(url: string, init: RequestInit) => Promise<Response>>(
      async () => new Response(JSON.stringify(prompt), { status: 201 }),
    );
    vi.stubGlobal("fetch", fetch);

    await expect(api.prompts.fromText("Greeting", hostedVoice.id, "Thank you for calling.")).resolves.toEqual(prompt);

    expect(fetch).toHaveBeenCalledWith("/api/v1/prompts/from-text?name=Greeting", {
      method: "POST",
      headers: { "X-Requested-With": "siphon-pbx", "Content-Type": "application/json" },
      body: JSON.stringify({ voice_id: hostedVoice.id, text: "Thank you for calling." }),
      credentials: "same-origin",
    });
  });

  it("rewrites a prompt's audio in place, so the prompt keeps its id", async () => {
    const fetch = vi.fn<(url: string, init: RequestInit) => Promise<Response>>(
      async () => new Response(JSON.stringify(prompt), { status: 200 }),
    );
    vi.stubGlobal("fetch", fetch);

    await expect(api.prompts.replaceAudioFromText(prompt.id, hostedVoice.id, "Second take.")).resolves.toEqual(prompt);

    expect(fetch).toHaveBeenCalledWith(`/api/v1/prompts/${prompt.id}/audio/from-text`, {
      method: "PUT",
      headers: { "X-Requested-With": "siphon-pbx", "Content-Type": "application/json" },
      body: JSON.stringify({ voice_id: hostedVoice.id, text: "Second take." }),
      credentials: "same-origin",
    });
  });

  it("never sends a key back, and reads the kinds and voices without one", async () => {
    const sent: { url: string; init: RequestInit }[] = [];
    const fetch = vi.fn<(url: string, init: RequestInit) => Promise<Response>>(async (url, init) => {
      sent.push({ url, init });
      return new Response("[]", { status: 200 });
    });
    vi.stubGlobal("fetch", fetch);

    await api.ai.kinds();
    await api.ai.voices();
    await api.ai.providers();
    await api.ai.createProvider({
      name: "Speech",
      kind: "cartesia",
      hosting: "cloud",
      base_url: "https://api.example.com",
      api_key: "sk-the-key",
    });
    // A change with no key keeps the stored one, so null is what an untouched key field sends.
    await api.ai.updateProvider("an-id", {
      name: "Speech",
      kind: "cartesia",
      hosting: "cloud",
      base_url: "https://api.example.com",
      api_key: null,
    });

    expect(sent.map((call) => `${call.init.method} ${call.url}`)).toEqual([
      "GET /api/v1/ai/provider-kinds",
      "GET /api/v1/ai/voices",
      "GET /api/v1/ai/providers",
      "POST /api/v1/ai/providers",
      "PUT /api/v1/ai/providers/an-id",
    ]);
    // The reads carry no body at all, so a key cannot ride one of them by accident.
    expect(sent.slice(0, 3).every((call) => call.init.body === undefined)).toBe(true);
    expect(String(sent[3]?.init.body)).toContain("sk-the-key");
    expect(String(sent[4]?.init.body)).toContain('"api_key":null');
  });
});
