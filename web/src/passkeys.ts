// Passkeys in the browser: the WebAuthn JSON siphon-pbx exchanges, turned into what navigator.credentials
// takes and back again, and what a page says around them. The server checks every answer; nothing here
// decides whether a passkey is accepted.

import { ApiError } from "./api/client";
import type {
  AssertionCredentialJSON,
  CreationOptionsJSON,
  CredentialDescriptorJSON,
  RegistrationCredentialJSON,
  RequestOptionsJSON,
} from "./api/types";

/** What a passkey dialog says on a page that is not a secure context. */
export const INSECURE_PAGE = "Passkeys need a secure page: open siphon-pbx over HTTPS, or on localhost.";
/** What it says in a browser without WebAuthn. */
export const NO_PASSKEYS = "This browser cannot use passkeys.";
/** What a passkey's name field says while it cannot be sent. */
export const NAME_PROBLEM = "Give the passkey a name, of at most 80 characters.";

const BASE64URL = /^[A-Za-z0-9_-]*$/;

/** The unpadded base64url of `bytes` (RFC 4648 section 5). */
export function base64urlEncode(bytes: ArrayBuffer | Uint8Array): string {
  const view = bytes instanceof Uint8Array ? bytes : new Uint8Array(bytes);
  let binary = "";
  for (const byte of view) binary += String.fromCharCode(byte);
  return btoa(binary).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
}

/** The bytes an unpadded base64url string is; throws on anything else. */
export function base64urlDecode(text: string): Uint8Array<ArrayBuffer> {
  if (!BASE64URL.test(text) || text.length % 4 === 1) {
    throw new Error("not unpadded base64url");
  }
  const binary = atob(text.replace(/-/g, "+").replace(/_/g, "/").padEnd(Math.ceil(text.length / 4) * 4, "="));
  const bytes = new Uint8Array(binary.length);
  for (let index = 0; index < binary.length; index += 1) bytes[index] = binary.charCodeAt(index);
  return bytes;
}

function descriptor(credential: CredentialDescriptorJSON): PublicKeyCredentialDescriptor {
  return {
    type: credential.type,
    id: base64urlDecode(credential.id),
    transports: credential.transports as AuthenticatorTransport[],
  };
}

/** Registration options as siphon-pbx sends them, as `navigator.credentials.create()` takes them. */
export function creationOptions(options: CreationOptionsJSON): PublicKeyCredentialCreationOptions {
  return {
    rp: { id: options.rp.id, name: options.rp.name },
    user: { id: base64urlDecode(options.user.id), name: options.user.name, displayName: options.user.displayName },
    challenge: base64urlDecode(options.challenge),
    pubKeyCredParams: options.pubKeyCredParams.map((parameters) => ({ type: parameters.type, alg: parameters.alg })),
    timeout: options.timeout,
    excludeCredentials: options.excludeCredentials.map(descriptor),
    authenticatorSelection: {
      residentKey: options.authenticatorSelection.residentKey,
      requireResidentKey: options.authenticatorSelection.requireResidentKey,
      userVerification: options.authenticatorSelection.userVerification,
    },
    attestation: options.attestation,
  };
}

/** Sign-in options as siphon-pbx sends them, as `navigator.credentials.get()` takes them. */
export function requestOptions(options: RequestOptionsJSON): PublicKeyCredentialRequestOptions {
  return {
    challenge: base64urlDecode(options.challenge),
    timeout: options.timeout,
    rpId: options.rpId,
    allowCredentials: options.allowCredentials.map(descriptor),
    userVerification: options.userVerification,
  };
}

/** The parts of a credential `navigator.credentials.create()` made that siphon-pbx reads. */
export interface CreatedCredential {
  rawId: ArrayBuffer;
  type: string;
  authenticatorAttachment: string | null;
  response: {
    clientDataJSON: ArrayBuffer;
    attestationObject: ArrayBuffer;
    getTransports?: () => string[];
  };
}

/** The parts of a credential `navigator.credentials.get()` answered with that siphon-pbx reads. */
export interface AssertedCredential {
  rawId: ArrayBuffer;
  type: string;
  authenticatorAttachment: string | null;
  response: {
    clientDataJSON: ArrayBuffer;
    authenticatorData: ArrayBuffer;
    signature: ArrayBuffer;
    userHandle: ArrayBuffer | null;
  };
}

/** A new passkey, as siphon-pbx takes it. Its id is written from the raw id, so the two always agree. */
export function registrationJSON(credential: CreatedCredential): RegistrationCredentialJSON {
  const id = base64urlEncode(credential.rawId);
  return {
    id,
    rawId: id,
    type: credential.type,
    response: {
      clientDataJSON: base64urlEncode(credential.response.clientDataJSON),
      attestationObject: base64urlEncode(credential.response.attestationObject),
      transports: credential.response.getTransports?.() ?? [],
    },
    clientExtensionResults: {},
    authenticatorAttachment: credential.authenticatorAttachment,
  };
}

/** A passkey's answer to a sign-in, as siphon-pbx takes it. */
export function assertionJSON(credential: AssertedCredential): AssertionCredentialJSON {
  const id = base64urlEncode(credential.rawId);
  return {
    id,
    rawId: id,
    type: credential.type,
    response: {
      clientDataJSON: base64urlEncode(credential.response.clientDataJSON),
      authenticatorData: base64urlEncode(credential.response.authenticatorData),
      signature: base64urlEncode(credential.response.signature),
      userHandle: credential.response.userHandle === null ? null : base64urlEncode(credential.response.userHandle),
    },
    clientExtensionResults: {},
    authenticatorAttachment: credential.authenticatorAttachment,
  };
}

/** Whether the browser has WebAuthn at all. It only does on a secure page. */
export function passkeysAvailable(scope: { PublicKeyCredential?: unknown }): boolean {
  return typeof scope.PublicKeyCredential === "function";
}

/** Why passkeys cannot be used on this page; null when they can. */
export function passkeysUnavailable(scope: { isSecureContext: boolean; PublicKeyCredential?: unknown }): string | null {
  if (!scope.isSecureContext) return INSECURE_PAGE;
  return passkeysAvailable(scope) ? null : NO_PASSKEYS;
}

/** Why a passkey's name cannot be sent yet; null when it can. The server checks it again. */
export function passkeyNameProblem(name: string): string | null {
  const trimmed = name.trim();
  return trimmed.length > 0 && [...trimmed].length <= 80 ? null : NAME_PROBLEM;
}

/** What to say when a passkey ceremony failed: the browser's refusals in words, siphon-pbx's own otherwise. */
export function passkeyFailure(failure: unknown): string {
  if (failure instanceof ApiError) return failure.message;
  if (failure instanceof DOMException) {
    if (failure.name === "NotAllowedError") return "No passkey was used: the request was cancelled or timed out.";
    if (failure.name === "InvalidStateError") return "This device already holds a passkey for your account.";
    if (failure.name === "SecurityError") return INSECURE_PAGE;
  }
  return failure instanceof Error ? failure.message : String(failure);
}

/** The ceremony a browser was asked for. */
export type Ceremony = "sign-in" | "registration";

/** A browser refused a ceremony for `rpId`, the hostname an organisation's passkeys are made for, on another
 *  of its hostnames. A browser without related origins support always does; one with it does when the first
 *  hostname's related origins document does not list this page's origin. */
export class PasskeysElsewhere extends Error {
  readonly rpId: string;
  readonly ceremony: Ceremony;

  constructor(rpId: string, ceremony: Ceremony) {
    super(
      ceremony === "sign-in"
        ? `This browser cannot sign in with a passkey on this address. This organisation's passkeys work at ${rpId}: sign in there with yours, or here with your password.`
        : `This browser cannot add a passkey on this address. This organisation's passkeys work at ${rpId}: add yours there, and sign in here with your password.`,
    );
    this.name = "PasskeysElsewhere";
    this.rpId = rpId;
    this.ceremony = ceremony;
  }
}

/** A hostname as it is compared: lower case, without a trailing dot. */
function comparableHostname(hostname: string): string {
  return hostname.toLowerCase().replace(/\.$/, "");
}

/** What to throw for `failure`, the browser's refusal of a ceremony for `rpId` on a page at `hostname`. A
 *  SecurityError for an ID that is not the page's hostname is the browser declining to use the organisation's
 *  passkeys here, said as where they work; anything else is passed on as it is. */
export function browserRefusal(failure: unknown, rpId: string, hostname: string, ceremony: Ceremony): unknown {
  if (
    failure instanceof DOMException &&
    failure.name === "SecurityError" &&
    comparableHostname(rpId) !== comparableHostname(hostname)
  ) {
    return new PasskeysElsewhere(rpId, ceremony);
  }
  return failure;
}

/** When a passkey was added and last used, by date. */
export function passkeyUse(passkey: { created_at: string; last_used_at: string | null }): string {
  const added = `Added ${passkey.created_at.slice(0, 10)}`;
  return passkey.last_used_at === null ? `${added}, never used` : `${added}, last used ${passkey.last_used_at.slice(0, 10)}`;
}

/** What a passkey's entry says when it no longer signs in: it was made for an address its account's passkeys
 *  are no longer made for, so no browser offers it. Null for a passkey that signs in. */
export function passkeyStanding(passkey: { hostname: string; usable: boolean }): string | null {
  return passkey.usable ? null : `Made for ${passkey.hostname}: it no longer signs you in. Delete it and add a new one.`;
}

/** Make a passkey for `options` with the browser's authenticator. */
export async function createPasskey(options: CreationOptionsJSON): Promise<RegistrationCredentialJSON> {
  let credential: Credential | null;
  try {
    credential = await navigator.credentials.create({ publicKey: creationOptions(options) });
  } catch (failure) {
    throw browserRefusal(failure, options.rp.id, window.location.hostname, "registration");
  }
  if (!credential) throw new Error("The browser made no passkey.");
  return registrationJSON(credential as unknown as CreatedCredential);
}

/** Answer `options` with one of the passkeys the browser holds for their relying party ID. */
export async function answerWithPasskey(options: RequestOptionsJSON): Promise<AssertionCredentialJSON> {
  let credential: Credential | null;
  try {
    credential = await navigator.credentials.get({ publicKey: requestOptions(options) });
  } catch (failure) {
    throw browserRefusal(failure, options.rpId, window.location.hostname, "sign-in");
  }
  if (!credential) throw new Error("No passkey was used.");
  return assertionJSON(credential as unknown as AssertedCredential);
}
