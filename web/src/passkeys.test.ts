import { describe, expect, it } from "vitest";
import { ApiError } from "./api/client";
import type { CreationOptionsJSON, RequestOptionsJSON } from "./api/types";
import {
  assertionJSON,
  base64urlDecode,
  base64urlEncode,
  browserRefusal,
  creationOptions,
  INSECURE_PAGE,
  NAME_PROBLEM,
  NO_PASSKEYS,
  PasskeysElsewhere,
  passkeyFailure,
  passkeyNameProblem,
  passkeyStanding,
  passkeysAvailable,
  passkeysUnavailable,
  passkeyUse,
  registrationJSON,
  requestOptions,
} from "./passkeys";

const hex = (text: string) => Uint8Array.from(text.match(/../g) ?? [], (pair) => Number.parseInt(pair, 16));
const utf8 = (text: string) => new TextEncoder().encode(text);

/** What siphon-pbx answered `POST /api/v1/session/passkeys/registration` with in its API test of a user adding a
 *  second passkey, printed by that test: the JSON the Rust server emits, keys in the order serde_json prints them. */
const CREATION_OPTIONS: CreationOptionsJSON = {
  attestation: "none",
  authenticatorSelection: { requireResidentKey: true, residentKey: "required", userVerification: "required" },
  challenge: "RoAqQXLlME-_hlUXvr4GYAgyadm_pqJCa__GXMF1AiU",
  excludeCredentials: [{ id: "z-sozfanL7tVBkYyNSaqIw", transports: ["internal"], type: "public-key" }],
  pubKeyCredParams: [
    { alg: -7, type: "public-key" },
    { alg: -8, type: "public-key" },
    { alg: -257, type: "public-key" },
  ],
  rp: { id: "office.test", name: "Example Office" },
  timeout: 300000,
  user: { displayName: "Alex Morgan", id: "zfjWXuVOQVa1U5ESbDlwpg", name: "admin@example.com" },
};

/** What siphon-pbx answered `POST /api/v1/session/passkey/options` with in the same test. */
const REQUEST_OPTIONS: RequestOptionsJSON = {
  allowCredentials: [],
  challenge: "TO-QwD-GjJ40MxKglx4PMXcmqylLirRDIT7WX40--3I",
  rpId: "office.test",
  timeout: 300000,
  userVerification: "required",
};

describe("the options siphon-pbx sends", () => {
  it("become what navigator.credentials.create() takes, every byte string decoded", () => {
    const options = creationOptions(CREATION_OPTIONS);
    expect(options.rp).toEqual({ id: "office.test", name: "Example Office" });
    expect(options.user.name).toBe("admin@example.com");
    expect(options.user.displayName).toBe("Alex Morgan");
    const userId = options.user.id as Uint8Array;
    expect(userId.length).toBe(16);
    expect(base64urlEncode(userId)).toBe("zfjWXuVOQVa1U5ESbDlwpg");
    const challenge = options.challenge as Uint8Array;
    expect(challenge.length).toBe(32);
    expect(base64urlEncode(challenge)).toBe("RoAqQXLlME-_hlUXvr4GYAgyadm_pqJCa__GXMF1AiU");
    expect(options.pubKeyCredParams).toEqual([
      { type: "public-key", alg: -7 },
      { type: "public-key", alg: -8 },
      { type: "public-key", alg: -257 },
    ]);
    expect(
      options.excludeCredentials?.map((credential) => [
        base64urlEncode(credential.id as Uint8Array),
        credential.type,
        credential.transports,
      ]),
    ).toEqual([["z-sozfanL7tVBkYyNSaqIw", "public-key", ["internal"]]]);
    expect(options.authenticatorSelection).toEqual({
      residentKey: "required",
      requireResidentKey: true,
      userVerification: "required",
    });
    expect(options.attestation).toBe("none");
    expect(options.timeout).toBe(300000);
  });

  it("become what navigator.credentials.get() takes", () => {
    const options = requestOptions(REQUEST_OPTIONS);
    const challenge = options.challenge as Uint8Array;
    expect(challenge.length).toBe(32);
    expect(base64urlEncode(challenge)).toBe("TO-QwD-GjJ40MxKglx4PMXcmqylLirRDIT7WX40--3I");
    expect(options.rpId).toBe("office.test");
    expect(options.allowCredentials).toEqual([]);
    expect(options.userVerification).toBe("required");
    expect(options.timeout).toBe(300000);
  });
});

describe("base64url", () => {
  it("matches the RFC 4648 test vectors without their padding", () => {
    // RFC 4648 section 10, the BASE64 vectors. None of them has a character where base64 and base64url
    // differ, so each is its base64url form once the padding is taken off.
    const vectors: [string, string][] = [
      ["", ""],
      ["f", "Zg=="],
      ["fo", "Zm8="],
      ["foo", "Zm9v"],
      ["foob", "Zm9vYg=="],
      ["fooba", "Zm9vYmE="],
      ["foobar", "Zm9vYmFy"],
    ];
    for (const [input, base64] of vectors) {
      const unpadded = base64.replace(/=+$/, "");
      expect(base64urlEncode(utf8(input))).toBe(unpadded);
      expect(base64urlDecode(unpadded)).toEqual(utf8(input));
    }
  });

  it("writes the url-safe characters as the WebAuthn test vectors do", () => {
    // W3C Web Authentication Level 3, sections 16.2 and 16.11: extraData_random, given both as hex and as
    // b64. The second has both characters base64url uses in place of base64's + and /.
    const vectors: [string, string][] = [
      ["06441e0e375c4c1ad70620302532c4e5", "BkQeDjdcTBrXBiAwJTLE5Q"],
      ["07f0d3e60ed90fffbd3932d85f922f11", "B_DT5g7ZD_-9OTLYX5IvEQ"],
    ];
    for (const [bytes, text] of vectors) {
      expect(base64urlEncode(hex(bytes))).toBe(text);
      expect(base64urlEncode(hex(bytes).buffer)).toBe(text);
      expect(base64urlDecode(text)).toEqual(hex(bytes));
    }
  });

  it("refuses anything but unpadded base64url", () => {
    for (const text of ["Zg==", "Zg=", "Z", "Zm9v+", "Zm9v/", "Zm 9v", "Zm9vé"]) {
      expect(() => base64urlDecode(text), text).toThrow();
    }
  });
});

describe("what the browser answers", () => {
  it("is sent as base64url, a new passkey's id written from its raw id", () => {
    const answer = registrationJSON({
      rawId: hex("f91f391d").buffer,
      type: "public-key",
      authenticatorAttachment: "platform",
      response: {
        clientDataJSON: utf8("{}").buffer,
        attestationObject: hex("a0").buffer,
        getTransports: () => ["internal", "hybrid"],
      },
    });
    expect(answer).toEqual({
      id: "-R85HQ",
      rawId: "-R85HQ",
      type: "public-key",
      response: { clientDataJSON: "e30", attestationObject: "oA", transports: ["internal", "hybrid"] },
      clientExtensionResults: {},
      authenticatorAttachment: "platform",
    });
    // A browser that cannot say its transports sends none.
    const plain = registrationJSON({
      rawId: hex("01").buffer,
      type: "public-key",
      authenticatorAttachment: null,
      response: { clientDataJSON: utf8("{}").buffer, attestationObject: hex("a0").buffer },
    });
    expect(plain.response.transports).toEqual([]);
  });

  it("carries a sign-in's signature and user handle as base64url, or no user handle", () => {
    const signedIn = (userHandle: ArrayBuffer | null) =>
      assertionJSON({
        rawId: hex("f91f391d").buffer,
        type: "public-key",
        authenticatorAttachment: "cross-platform",
        response: {
          clientDataJSON: utf8("{}").buffer,
          authenticatorData: hex("a0").buffer,
          signature: hex("f91f391d").buffer,
          userHandle,
        },
      });
    expect(signedIn(hex("a0").buffer)).toEqual({
      id: "-R85HQ",
      rawId: "-R85HQ",
      type: "public-key",
      response: { clientDataJSON: "e30", authenticatorData: "oA", signature: "-R85HQ", userHandle: "oA" },
      clientExtensionResults: {},
      authenticatorAttachment: "cross-platform",
    });
    expect(signedIn(null).response.userHandle).toBeNull();
  });
});

describe("whether passkeys can be used here", () => {
  it("takes a secure page and a browser with WebAuthn", () => {
    const webauthn = function PublicKeyCredential() {};
    expect(passkeysUnavailable({ isSecureContext: false, PublicKeyCredential: webauthn })).toBe(INSECURE_PAGE);
    expect(passkeysUnavailable({ isSecureContext: false })).toBe(INSECURE_PAGE);
    expect(passkeysUnavailable({ isSecureContext: true })).toBe(NO_PASSKEYS);
    expect(passkeysUnavailable({ isSecureContext: true, PublicKeyCredential: webauthn })).toBeNull();
    expect(passkeysAvailable({ PublicKeyCredential: webauthn })).toBe(true);
    expect(passkeysAvailable({})).toBe(false);
  });
});

describe("a passkey", () => {
  it("has a name of at most 80 characters", () => {
    expect(passkeyNameProblem("Work laptop")).toBeNull();
    expect(passkeyNameProblem("x".repeat(80))).toBeNull();
    for (const name of ["", "   ", "x".repeat(81)]) {
      expect(passkeyNameProblem(name)).toBe(NAME_PROBLEM);
    }
  });

  it("says when it was added and last used", () => {
    expect(passkeyUse({ created_at: "2026-09-14T09:00:00Z", last_used_at: null })).toBe("Added 2026-09-14, never used");
    expect(passkeyUse({ created_at: "2026-09-14T09:00:00Z", last_used_at: "2026-09-15T07:30:00.123Z" })).toBe(
      "Added 2026-09-14, last used 2026-09-15",
    );
  });

  it("failing says what happened in words", () => {
    expect(passkeyFailure(new DOMException("denied", "NotAllowedError"))).toBe(
      "No passkey was used: the request was cancelled or timed out.",
    );
    expect(passkeyFailure(new DOMException("held", "InvalidStateError"))).toBe(
      "This device already holds a passkey for your account.",
    );
    expect(passkeyFailure(new DOMException("insecure", "SecurityError"))).toBe(INSECURE_PAGE);
    expect(passkeyFailure(new ApiError(403, "passkey", "the passkey was refused: the origin is not this site's", null))).toBe(
      "the passkey was refused: the origin is not this site's",
    );
    expect(passkeyFailure(new Error("siphon-pbx cannot be reached"))).toBe("siphon-pbx cannot be reached");
  });

  it("made for another hostname says where passkeys work, when a browser without related origins support refuses it", () => {
    const refusal = new DOMException("The relying party ID is not a registrable domain suffix of the origin", "SecurityError");

    const signingIn = browserRefusal(refusal, "office.test", "annex.test", "sign-in");
    expect(signingIn).toBeInstanceOf(PasskeysElsewhere);
    expect(passkeyFailure(signingIn)).toBe(
      "This browser cannot sign in with a passkey on this address. This organisation's passkeys work at office.test: sign in there with yours, or here with your password.",
    );
    const adding = browserRefusal(refusal, "office.test", "annex.test", "registration");
    expect(passkeyFailure(adding)).toBe(
      "This browser cannot add a passkey on this address. This organisation's passkeys work at office.test: add yours there, and sign in here with your password.",
    );

    // On the hostname the passkeys are made for, the same refusal is about the page, as before.
    for (const hostname of ["office.test", "Office.Test."]) {
      const here = browserRefusal(refusal, "office.test", hostname, "sign-in");
      expect(here, hostname).toBe(refusal);
      expect(passkeyFailure(here)).toBe(INSECURE_PAGE);
    }
    // Anything but that refusal is said as it was, wherever the page is.
    const cancelled = new DOMException("denied", "NotAllowedError");
    expect(browserRefusal(cancelled, "office.test", "annex.test", "sign-in")).toBe(cancelled);
    const refusedByServer = new ApiError(403, "passkey", "the passkey was refused: the origin is not this site's", null);
    expect(browserRefusal(refusedByServer, "office.test", "annex.test", "sign-in")).toBe(refusedByServer);
  });

  it("made for an address its account's passkeys are no longer made for says so", () => {
    expect(passkeyStanding({ hostname: "office.test", usable: true })).toBeNull();
    expect(passkeyStanding({ hostname: "annex.test", usable: false })).toBe(
      "Made for annex.test: it no longer signs you in. Delete it and add a new one.",
    );
  });
});
