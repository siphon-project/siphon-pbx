// The deployment's wildcard certificate, as the console's Security section edits it: one `*.<base>`
// certificate the TLS proxy obtains through Route 53 or Cloudflare and serves for every name one label under
// the base, so no organisation's hostname there is published in the certificate transparency logs.
//
// The credentials are write-only: the server never sends them back, only whether each is stored. A field left
// empty here keeps the stored credential where it still belongs (the same provider, and for Route 53 the same
// access key id), which is the server's rule too; these helpers say so before a save is refused.

import type { CertificateStatus, DnsProviderKind, WildcardView, WrittenWildcard } from "./api/types";

/** What the card's form holds. Credentials start empty, whatever is stored. */
export interface CertificateDraft {
  base: string;
  provider: DnsProviderKind;
  region: string;
  accessKeyId: string;
  secretAccessKey: string;
  hostedZoneId: string;
  apiToken: string;
  zoneToken: string;
  /** Remove the stored Cloudflare zone token. */
  removeZoneToken: boolean;
}

export function certificateDraftOf(stored: WildcardView | null): CertificateDraft {
  return {
    base: stored?.base ?? "",
    provider: stored?.provider ?? "cloudflare",
    region: stored?.region ?? "",
    accessKeyId: stored?.access_key_id ?? "",
    secretAccessKey: "",
    hostedZoneId: stored?.hosted_zone_id ?? "",
    apiToken: "",
    zoneToken: "",
    removeZoneToken: false,
  };
}

/** The base as the server stores it: trimmed, lower case, one trailing dot forgiven. */
export function normalisedBase(base: string): string {
  return base.trim().toLowerCase().replace(/\.$/, "");
}

/** Whether `name` is one label under `base`, which is exactly what `*.<base>` covers. */
export function covers(base: string, name: string): boolean {
  const normal = normalisedBase(base);
  const host = normalisedBase(name);
  if (!normal || !host.endsWith(`.${normal}`)) return false;
  const label = host.slice(0, host.length - normal.length - 1);
  return label.length > 0 && !label.includes(".");
}

/** A Cloudflare API token's form, as the proxy's Cloudflare plugin checks it. */
export function isCloudflareToken(token: string): boolean {
  return /^cf(ut|at)_[A-Za-z0-9_-]{32,256}$/.test(token) || /^[A-Za-z0-9_-]{35,50}$/.test(token);
}

/** Why the draft cannot be saved yet, or null. Never repeats a credential. */
export function certificateProblem(
  draft: CertificateDraft,
  stored: WildcardView | null,
  consoleHost: string,
): string | null {
  const base = normalisedBase(draft.base);
  if (!base) return "Give the base the wildcard sits on.";
  if (base.startsWith("*")) return "Write the base without the *.: for *.pbx.example.com, write pbx.example.com.";
  if (!base.includes(".")) return "The base must be a name of at least two labels, such as pbx.example.com.";
  if (covers(base, consoleHost)) {
    return `The console, ${consoleHost}, is one label under ${base}: until the wildcard is issued it would not be served. Serve the console at ${base} itself or outside it.`;
  }
  const sameProvider = stored?.provider === draft.provider ? stored : null;
  if (draft.provider === "route53") {
    if (!draft.region.trim()) return "Give the AWS region, such as us-east-1.";
    if (!draft.accessKeyId.trim()) return "Give the access key id.";
    const keyKept = sameProvider !== null && sameProvider.access_key_id === draft.accessKeyId.trim();
    if (!draft.secretAccessKey.trim() && !keyKept) return "Give the secret access key for this access key id.";
    return null;
  }
  const token = draft.apiToken.trim();
  if (!token && sameProvider === null) return "Give the Cloudflare API token.";
  if (token && !isCloudflareToken(token)) return "That is not the form of a Cloudflare API token.";
  const zone = draft.zoneToken.trim();
  if (zone && !isCloudflareToken(zone)) return "That is not the form of a Cloudflare zone token.";
  return null;
}

/** The body a save sends: the chosen provider's fields alone, and a credential only when one was typed. */
export function writtenOf(draft: CertificateDraft): WrittenWildcard {
  const typed = (value: string) => {
    const trimmed = value.trim();
    return trimmed ? trimmed : undefined;
  };
  const base = normalisedBase(draft.base);
  if (draft.provider === "route53") {
    const written: WrittenWildcard = {
      base,
      provider: "route53",
      region: draft.region.trim(),
      access_key_id: draft.accessKeyId.trim(),
    };
    const secret = typed(draft.secretAccessKey);
    if (secret) written.secret_access_key = secret;
    const zone = typed(draft.hostedZoneId);
    if (zone) written.hosted_zone_id = zone;
    return written;
  }
  const written: WrittenWildcard = { base, provider: "cloudflare" };
  const token = typed(draft.apiToken);
  if (token) written.api_token = token;
  const zone = typed(draft.zoneToken);
  if (zone) written.zone_token = zone;
  else if (draft.removeZoneToken) written.zone_token = null;
  return written;
}

/** What is configured, in a sentence. */
export function describeCertificate(status: CertificateStatus): string {
  const wildcard = status.wildcard;
  if (!wildcard) {
    return "No wildcard certificate: every name, each organisation's included, gets a certificate of its own on its first visit, and each appears in the public certificate transparency logs.";
  }
  const through = wildcard.provider === "route53" ? "Route 53" : "Cloudflare";
  const how =
    status.issuer === "internal"
      ? "issued by the proxy's own authority (the DNS provider is not used while it issues internally)"
      : `issued by a DNS challenge through ${through}`;
  return `${wildcard.site}, ${how}, serves every name one label under ${wildcard.base}: none of them gets a certificate of its own. ${wildcard.base} itself, and every other name, gets a certificate of its own on its first visit as before.`;
}

/** The DNS records the operator has to make. */
export function dnsRecordsNotice(base: string): string {
  const normal = normalisedBase(base) || "<base>";
  return `Point *.${normal} at this machine (an A or AAAA record, or a CNAME to the console's name). ${normal} itself is not under the wildcard; point it here too only if a site is served there.`;
}

/** What each provider needs from its account, said where its credentials are typed. */
export function providerNotice(provider: DnsProviderKind): string {
  return provider === "route53"
    ? "An IAM user's access key, allowed route53:ChangeResourceRecordSets and route53:ListResourceRecordSets on the base's hosted zone, route53:GetChange on its changes, and route53:ListHostedZonesByName unless the hosted zone id is given. The machine's own role is not used."
    : "A scoped API token with Zone.Zone:Read and Zone.DNS:Edit on the base's zone. A separate zone token (Zone.Zone:Read) is the plugin's older, deprecated form; leave it empty unless you already use one.";
}
