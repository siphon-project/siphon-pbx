import { afterEach, describe, expect, it, vi } from "vitest";
import { ApiError, api, whenUnauthorized } from "./client";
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
