import { describe, expect, it } from "vitest";
import type { CertificateStatus, WildcardView } from "./api/types";
import {
  certificateDraftOf,
  certificateProblem,
  covers,
  describeCertificate,
  isCloudflareToken,
  writtenOf,
} from "./certificate";

/** Visibly fake credentials of each provider's form. */
const FAKE_TOKEN = "cfut_FAKEtokenFORtestsONLYnotREAL0123456789";
const FAKE_SECRET_KEY = "FAKEsecretFORtestsONLYnotREAL0000000000+/";

const STORED_CLOUDFLARE: WildcardView = {
  base: "tenants.example.com",
  site: "*.tenants.example.com",
  provider: "cloudflare",
  region: null,
  access_key_id: null,
  hosted_zone_id: null,
  secret_stored: true,
  zone_token_stored: true,
};

const STORED_ROUTE53: WildcardView = {
  ...STORED_CLOUDFLARE,
  provider: "route53",
  region: "eu-central-1",
  access_key_id: "AKIAFAKEFORTESTS0000",
  zone_token_stored: false,
};

describe("the wildcard certificate card", () => {
  it("covers one label under the base and nothing else", () => {
    expect(covers("tenants.example.com", "office.tenants.example.com")).toBe(true);
    for (const outside of ["tenants.example.com", "a.office.tenants.example.com", "office.example.com", "xtenants.example.com"]) {
      expect(covers("tenants.example.com", outside)).toBe(false);
    }
  });

  it("takes a Cloudflare token only in the form the proxy's plugin takes", () => {
    expect(isCloudflareToken(FAKE_TOKEN)).toBe(true);
    expect(isCloudflareToken("a".repeat(35))).toBe(true);
    for (const refused of ["", "a".repeat(34), "cfut_short", "{env.CF_API_TOKEN}", `"${FAKE_TOKEN}"`]) {
      expect(isCloudflareToken(refused)).toBe(false);
    }
  });

  /** A credential is never pre-filled: the server never sends one back. */
  it("starts with empty credentials whatever is stored", () => {
    const draft = certificateDraftOf(STORED_ROUTE53);
    expect(draft.secretAccessKey).toBe("");
    expect(draft.apiToken).toBe("");
    expect(draft.accessKeyId).toBe("AKIAFAKEFORTESTS0000");
  });

  it("sends only the chosen provider's fields, and a credential only when one was typed", () => {
    const keeping = writtenOf({ ...certificateDraftOf(STORED_CLOUDFLARE), base: " Tenants.Example.com. " });
    expect(keeping).toEqual({ base: "tenants.example.com", provider: "cloudflare" });
    const typed = writtenOf({ ...certificateDraftOf(STORED_CLOUDFLARE), apiToken: FAKE_TOKEN });
    expect(typed.api_token).toBe(FAKE_TOKEN);
    const removing = writtenOf({ ...certificateDraftOf(STORED_CLOUDFLARE), removeZoneToken: true });
    expect(removing.zone_token).toBeNull();
    const route53 = writtenOf({ ...certificateDraftOf(STORED_ROUTE53), secretAccessKey: FAKE_SECRET_KEY });
    expect(route53).toEqual({
      base: "tenants.example.com",
      provider: "route53",
      region: "eu-central-1",
      access_key_id: "AKIAFAKEFORTESTS0000",
      secret_access_key: FAKE_SECRET_KEY,
    });
    expect("api_token" in route53).toBe(false);
  });

  it("asks for a credential only where none is stored for it", () => {
    const empty = { ...certificateDraftOf(null), base: "tenants.example.com" };
    expect(certificateProblem(empty, null, "pbx.example.com")).toBe("Give the Cloudflare API token.");
    // The control: the same form against a stored Cloudflare setting can be sent, since empty keeps it.
    expect(certificateProblem(certificateDraftOf(STORED_CLOUDFLARE), STORED_CLOUDFLARE, "pbx.example.com")).toBeNull();
    // Another access key id needs its own secret.
    const otherKey = { ...certificateDraftOf(STORED_ROUTE53), accessKeyId: "AKIAFAKEFORTESTS1111" };
    expect(certificateProblem(otherKey, STORED_ROUTE53, "pbx.example.com")).toBe(
      "Give the secret access key for this access key id.",
    );
    expect(certificateProblem(certificateDraftOf(STORED_ROUTE53), STORED_ROUTE53, "pbx.example.com")).toBeNull();
  });

  it("refuses a base the console sits one label under, and says nothing that repeats a token", () => {
    const draft = { ...certificateDraftOf(null), base: "example.com", apiToken: FAKE_TOKEN };
    expect(certificateProblem(draft, null, "pbx.example.com")).toContain("one label under example.com");
    expect(certificateProblem({ ...draft, base: "*.example.com" }, null, "pbx.example.com")).toContain("without the *.");
    const malformed = { ...certificateDraftOf(null), base: "tenants.example.com", apiToken: "FAKE malformed" };
    const problem = certificateProblem(malformed, null, "pbx.example.com") ?? "";
    expect(problem).toContain("not the form");
    expect(problem).not.toContain("FAKE malformed");
  });

  it("never claims the certificate was issued", () => {
    const status: CertificateStatus = {
      configured: true,
      issuer: "acme",
      console_host: "pbx.example.com",
      wildcard: STORED_CLOUDFLARE,
      issuance: "Configured.",
    };
    expect(describeCertificate(status)).toContain("issued by a DNS challenge through Cloudflare");
    expect(describeCertificate(status)).not.toMatch(/\bwas issued\b|\bis issued\b/);
    expect(describeCertificate({ ...status, issuer: "internal" })).toContain("DNS provider is not used");
    expect(describeCertificate({ ...status, wildcard: null })).toContain("certificate transparency logs");
  });
});
