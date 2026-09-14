import { afterEach, describe, expect, it, vi } from "vitest";
import { api } from "./client";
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
