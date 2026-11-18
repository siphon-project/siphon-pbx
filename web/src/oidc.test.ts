import { afterEach, describe, expect, it, vi } from "vitest";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import type { SignInMethods } from "./api/types";
import { DEFAULT_METHODS, offers, oidcErrorMessage, oidcReturn, oidcStartUrl, providerOnly } from "./oidc";
import { SignIn } from "./pages/SignIn";

afterEach(() => {
  vi.unstubAllGlobals();
});

// The codes the server's callback and start can answer with, as the sign-in page is told them.
const CODES = [
  "oidc_expired",
  "oidc_denied",
  "oidc_failed",
  "oidc_unavailable",
  "oidc_not_allowed",
  "oidc_no_account",
  "oidc_unverified_email",
  "oidc_email_missing",
  "oidc_linked_elsewhere",
  "oidc_busy",
];

describe("the sentence for a refused provider sign-in", () => {
  it("is its own for every code the server sends, and never the code itself", () => {
    const sentences = CODES.map(oidcErrorMessage);
    expect(new Set(sentences).size).toBe(CODES.length);
    for (const [index, sentence] of sentences.entries()) {
      expect(sentence.endsWith(".")).toBe(true);
      expect(sentence).not.toContain(CODES[index] ?? "");
    }
  });

  it("is a general one for a code this page does not know, which says nothing the URL put there", () => {
    const general = oidcErrorMessage("whatever");
    expect(general).toContain("did not work");
    expect(CODES.map(oidcErrorMessage)).not.toContain(general);
    expect(oidcErrorMessage("<script>")).toBe(general);
  });
});

describe("coming back from the provider", () => {
  it("reads the refusal and keeps the rest of the address as where to go on", () => {
    expect(oidcReturn({ pathname: "/", search: "?oidc_error=oidc_denied" })).toEqual({ error: "oidc_denied", returnTo: "/" });
    expect(oidcReturn({ pathname: "/flows", search: "?a=1&oidc_error=oidc_busy" })).toEqual({ error: "oidc_busy", returnTo: "/flows?a=1" });
    // Positive control: no refusal is none, with the address untouched.
    expect(oidcReturn({ pathname: "/flows", search: "?a=1" })).toEqual({ error: null, returnTo: "/flows?a=1" });
    expect(oidcReturn({ pathname: "/", search: "" })).toEqual({ error: null, returnTo: "/" });
  });

  it("starts at the server with the return path escaped", () => {
    expect(oidcStartUrl("/flows?a=1&b=2")).toBe("/api/v1/session/oidc/start?return=%2Fflows%3Fa%3D1%26b%3D2");
  });
});

const PASSWORD_AND_PASSKEY: SignInMethods = { password: true, passkey: true, oidc: false };
const OIDC: SignInMethods = { password: false, passkey: false, oidc: true };
const ALL: SignInMethods = { password: true, passkey: true, oidc: true };

function page(methods: SignInMethods | null, oidcError: string | null = null): string {
  vi.stubGlobal("window", { PublicKeyCredential: function PublicKeyCredential() {}, location: { pathname: "/flows", search: "" } });
  return renderToStaticMarkup(
    createElement(SignIn, {
      title: "Sign in",
      note: "With your account for this organisation.",
      signIn: async () => null,
      completeSignIn: async () => undefined,
      passkeyOptions: async () => {
        throw new Error("not used");
      },
      signInWithPasskey: async () => undefined,
      methods,
      oidcError,
      returnTo: "/flows",
    }),
  );
}

describe("what the sign-in page offers", () => {
  it("is passwords and passkeys until the server has said, and where the provider is not offered", () => {
    for (const markup of [page(null), page(DEFAULT_METHODS), page(PASSWORD_AND_PASSKEY)]) {
      expect(markup).toContain("Password");
      expect(markup).toContain("Sign in with a passkey");
      expect(markup).not.toContain("organisation&#x27;s account");
      expect(markup).not.toContain("oidc/start");
    }
  });

  it("is the provider alone where the organisation allows nothing else", () => {
    const markup = page(OIDC);
    expect(markup).toContain("Sign in with your organisation&#x27;s account");
    expect(markup).toContain('href="/api/v1/session/oidc/start?return=%2Fflows"');
    expect(markup).not.toContain("Password");
    expect(markup).not.toContain("E-mail address");
    expect(markup).not.toContain("passkey");
    expect(markup).toContain("btn primary");
  });

  it("is all three where all are allowed, with the password still the one primary action", () => {
    const markup = page(ALL);
    expect(markup).toContain("Password");
    expect(markup).toContain("Sign in with a passkey");
    expect(markup).toContain("Sign in with your organisation&#x27;s account");
    expect(markup.match(/btn primary/g)?.length).toBe(1);
    expect(markup).toContain('type="submit"');
  });

  it("offers exactly what each setting means", () => {
    expect(offers(PASSWORD_AND_PASSKEY)).toEqual({ form: true, passkey: true, provider: false, providerIsPrimary: false });
    expect(offers(OIDC)).toEqual({ form: false, passkey: false, provider: true, providerIsPrimary: true });
    expect(offers(ALL)).toEqual({ form: true, passkey: true, provider: true, providerIsPrimary: false });
  });

  it("says why somebody came back, for each code, above whatever is offered", () => {
    for (const code of CODES) {
      const markup = page(ALL, code);
      expect(markup).toContain(oidcErrorMessage(code).replace(/'/g, "&#x27;"));
    }
    expect(page(ALL, "nonsense")).toContain("did not work");
    expect(page(ALL, null)).not.toContain("notice crit");
  });
});

describe("an organisation locked to its identity provider", () => {
  it("is the provider-only setting and no other, so the operator's way back is offered for it alone", () => {
    expect(providerOnly(OIDC)).toBe(true);
    expect(providerOnly(PASSWORD_AND_PASSKEY)).toBe(false);
    expect(providerOnly(ALL)).toBe(false);
    expect(providerOnly(DEFAULT_METHODS)).toBe(false);
  });
});
