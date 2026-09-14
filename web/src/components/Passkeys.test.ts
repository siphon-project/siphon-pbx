import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { afterEach, describe, expect, it, vi } from "vitest";
import { api } from "../api/client";
import type { RegistrationCredentialJSON } from "../api/types";
import { AddPasskey } from "./Passkeys";

const PASSWORD = "correct horse battery staple";

describe("adding a passkey", () => {
  afterEach(() => {
    vi.unstubAllGlobals();
  });

  it("asks for the account's password along with the passkey's name", () => {
    const markup = renderToStaticMarkup(
      createElement(AddPasskey, { passkeys: api.passkeys, unavailable: null, onDone: () => undefined }),
    );
    expect(markup).toContain("Name");
    expect(markup).toContain("Your password");
    expect(markup).toMatch(/<input[^>]*type="password"[^>]*autocomplete="current-password"/i);
  });

  it("sends the password with the options request and again with the new passkey", async () => {
    const sent: { url: string; body: unknown }[] = [];
    vi.stubGlobal(
      "fetch",
      vi.fn(async (url: string, init: RequestInit) => {
        sent.push({ url, body: JSON.parse(String(init.body)) });
        return new Response("{}", { status: 200 });
      }),
    );
    const credential: RegistrationCredentialJSON = {
      id: "AQID",
      rawId: "AQID",
      type: "public-key",
      response: { clientDataJSON: "e30", attestationObject: "oA", transports: ["internal"] },
      clientExtensionResults: {},
      authenticatorAttachment: "platform",
    };
    await api.passkeys.registrationOptions(PASSWORD);
    await api.passkeys.add("Laptop", PASSWORD, credential);
    await api.operator.passkeys.registrationOptions(PASSWORD);
    await api.operator.passkeys.add("Console key", PASSWORD, credential);
    expect(sent).toEqual([
      { url: "/api/v1/session/passkeys/registration", body: { password: PASSWORD } },
      { url: "/api/v1/session/passkeys", body: { name: "Laptop", password: PASSWORD, credential } },
      { url: "/api/v1/operator/session/passkeys/registration", body: { password: PASSWORD } },
      { url: "/api/v1/operator/session/passkeys", body: { name: "Console key", password: PASSWORD, credential } },
    ]);
  });
});
