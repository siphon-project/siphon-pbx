// The deployment's own security settings, at the console. One card per setting: the country and network
// rules, the address rules the TLS proxy enforces, the carrier networks exempt from the SIP abuse controls,
// and the wildcard certificate the proxy serves.

import { useCallback, useEffect, useState } from "react";
import { ApiError, api } from "../api/client";
import type { AddressStatus, CertificateStatus, DnsProviderKind, GeoStatus } from "../api/types";
import {
  ADDRESS_SCOPE_NOTICE,
  addressesWouldRefuseYou,
  describeAddresses,
  parseNetworks,
  proxyFailure,
  rateLimitDraftOf,
  rateLimitOfDraft,
  rateLimitProblem,
  verdictAtConsole,
  writtenNetworks,
  type RateLimitDraft,
} from "../addresses";
import {
  certificateDraftOf,
  certificateProblem,
  describeCertificate,
  dnsRecordsNotice,
  providerNotice,
  writtenOf,
  type CertificateDraft,
} from "../certificate";
import { Field, SwitchRow } from "../components/Fields";
import { Icon } from "../components/Icon";
import { Confirm } from "../components/Modal";
import { CarrierNetworksCard } from "./CarrierNetworks";
import { Topbar } from "../components/Page";
import { toast, toastError } from "../components/Toasts";
import {
  LICENCE_NOTICE,
  SCOPE_NOTICE,
  available,
  describeDatabase,
  describeGeo,
  ignoredBanner,
  inUse,
  parseAsns,
  parseCountries,
  warningFor,
  wouldRefuseYou,
  written,
} from "../geo";

export function SecurityPage() {
  return (
    <>
      <Topbar title="Security" />
      {/* The page is the scroll container, so it spans the window and its scrollbar sits at the edge; a
          width cap on it put the scrollbar in the middle of the screen. */}
      <div className="page">
        <div className="columns">
          <div className="stack">
            <AddressesCard />
            <CarrierNetworksCard />
          </div>
          <div className="stack">
            <GeoCard />
            <CertificateCard />
          </div>
        </div>
      </div>
    </>
  );
}

interface Draft {
  allowCountries: string;
  denyCountries: string;
  allowAsns: string;
  denyAsns: string;
}

function draftOf(status: GeoStatus): Draft {
  return {
    allowCountries: written(status.rules.countries.allow),
    denyCountries: written(status.rules.countries.deny),
    allowAsns: written(status.rules.asns.allow),
    denyAsns: written(status.rules.asns.deny),
  };
}

function GeoCard() {
  const [status, setStatus] = useState<GeoStatus | null>(null);
  const [draft, setDraft] = useState<Draft | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [confirming, setConfirming] = useState(false);

  const show = useCallback((loaded: GeoStatus) => {
    setStatus(loaded);
    setDraft(draftOf(loaded));
  }, []);

  const load = useCallback(async () => {
    try {
      show(await api.operator.security.geo());
    } catch (failure) {
      toastError(failure);
    }
  }, [show]);

  useEffect(() => {
    void load();
  }, [load]);

  if (!status || !draft) {
    return (
      <div className="card panel">
        <div className="loading">Loading…</div>
      </div>
    );
  }

  const countryInUse = inUse(status.country);
  const asnInUse = inUse(status.asn);
  const allowCountries = parseCountries(draft.allowCountries);
  const denyCountries = parseCountries(draft.denyCountries);
  const allowAsns = parseAsns(draft.allowAsns);
  const denyAsns = parseAsns(draft.denyAsns);
  const problem = [allowCountries, denyCountries, allowAsns, denyAsns]
    .map((parsed) => ("error" in parsed ? parsed.error : null))
    .find((message) => message !== null);
  const rules =
    "countries" in allowCountries && "countries" in denyCountries && "asns" in allowAsns && "asns" in denyAsns
      ? {
          countries: { allow: allowCountries.countries, deny: denyCountries.countries },
          asns: { allow: allowAsns.asns, deny: denyAsns.asns },
        }
      : null;
  const banner = ignoredBanner(status);
  const hasRules =
    status.rules.countries.allow.length + status.rules.countries.deny.length + status.rules.asns.allow.length +
      status.rules.asns.deny.length >
    0;

  const save = async () => {
    if (!rules) return;
    setBusy(true);
    setError(null);
    try {
      show(await api.operator.security.setGeo(rules));
      toast("Geo rules saved");
    } catch (failure) {
      if (wouldRefuseYou(failure) && failure instanceof Error) setError(failure.message);
      else toastError(failure);
    } finally {
      setBusy(false);
    }
  };

  const clear = async () => {
    setBusy(true);
    try {
      await api.operator.security.clearGeo();
      toast("Geo rules cleared");
      await load();
    } catch (failure) {
      toastError(failure);
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="card panel stack">
      <div className="panel-head">
        <h2>Countries and networks</h2>
      </div>
      <p className="muted" style={{ margin: 0 }}>
        {SCOPE_NOTICE}
      </p>
      <table className="table">
        <tbody>
          <tr>
            <td>Country database</td>
            <td className="mono">{describeDatabase(status.country)}</td>
          </tr>
          <tr>
            <td>Network (ASN) database</td>
            <td className="mono">{describeDatabase(status.asn)}</td>
          </tr>
        </tbody>
      </table>
      <p className="faint" style={{ margin: 0, fontSize: 12.5 }}>
        {LICENCE_NOTICE}
      </p>
      {banner ? (
        <div className="notice warn">
          <Icon name="warning" />
          <span>{banner}</span>
        </div>
      ) : null}
      {!available(status) ? (
        <div className="notice">
          <Icon name="shield" />
          <span>
            {status.configured
              ? "Geo is unavailable: no database in the geo directory could be loaded."
              : "Geo is unavailable: no geo directory is configured (SIPHON_PBX_GEOIP_DIR)."}{" "}
            Country and network rules can be set once a database is there.
          </span>
        </div>
      ) : (
        <>
          <div className="notice">
            <Icon name="shield" />
            <span>{describeGeo(status.rules)}</span>
          </div>
          {countryInUse ? (
            <>
              <Field label="Allow only these countries" hint="Two-letter codes such as NL, DE; UNK for an address the database cannot place. Empty allows every country.">
                <input
                  className="input mono"
                  value={draft.allowCountries}
                  onChange={(event) => setDraft({ ...draft, allowCountries: event.target.value })}
                  placeholder="NL, BE, UNK"
                  spellCheck={false}
                />
              </Field>
              <Field label="Deny these countries" hint="A denied country is refused whatever the allow list says.">
                <input
                  className="input mono"
                  value={draft.denyCountries}
                  onChange={(event) => setDraft({ ...draft, denyCountries: event.target.value })}
                  spellCheck={false}
                />
              </Field>
            </>
          ) : null}
          {asnInUse ? (
            <>
              <Field label="Allow only these networks" hint="Autonomous system numbers such as 64496; UNK for an address the database cannot place. Empty allows every network.">
                <input
                  className="input mono"
                  value={draft.allowAsns}
                  onChange={(event) => setDraft({ ...draft, allowAsns: event.target.value })}
                  spellCheck={false}
                />
              </Field>
              <Field label="Deny these networks" hint="A denied network is refused whatever the allow list says.">
                <input
                  className="input mono"
                  value={draft.denyAsns}
                  onChange={(event) => setDraft({ ...draft, denyAsns: event.target.value })}
                  spellCheck={false}
                />
              </Field>
            </>
          ) : null}
          {rules && warningFor(rules) ? (
            <div className="notice warn">
              <Icon name="warning" />
              <span>{warningFor(rules)}</span>
            </div>
          ) : null}
          {error ? (
            <div className="notice crit">
              <Icon name="warning" />
              <span>{error}</span>
            </div>
          ) : null}
        </>
      )}
      <div className="panel-foot" style={{ alignItems: "center" }}>
        <span className="faint" style={{ marginRight: "auto", fontSize: 12.5 }}>
          {problem ?? ""}
        </span>
        <button className="btn" type="button" disabled={busy || !hasRules} onClick={() => setConfirming(true)}>
          Clear rules
        </button>
        {available(status) ? (
          <button className="btn primary" type="button" disabled={busy || rules === null} onClick={() => void save()}>
            {busy ? "Saving…" : "Save"}
          </button>
        ) : null}
      </div>
      {confirming ? (
        <Confirm
          title="Clear every geo rule?"
          message="Every country and network may reach this deployment again, its calls and registrations included."
          confirm="Clear rules"
          onConfirm={() => void clear()}
          onClose={() => setConfirming(false)}
        />
      ) : null}
    </div>
  );
}

interface AddressDraft {
  allow: string;
  deny: string;
  consoleAllow: string;
  rateLimit: RateLimitDraft;
}

function addressDraftOf(status: AddressStatus): AddressDraft {
  return {
    allow: writtenNetworks(status.rules.allow),
    deny: writtenNetworks(status.rules.deny),
    consoleAllow: writtenNetworks(status.rules.console_allow),
    rateLimit: rateLimitDraftOf(status.rules.rate_limit, status.rate_limit_bounds),
  };
}

function AddressesCard() {
  const [status, setStatus] = useState<AddressStatus | null>(null);
  const [draft, setDraft] = useState<AddressDraft | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [confirming, setConfirming] = useState(false);

  const show = useCallback((loaded: AddressStatus) => {
    setStatus(loaded);
    setDraft(addressDraftOf(loaded));
  }, []);

  const load = useCallback(async () => {
    try {
      show(await api.operator.security.addresses());
    } catch (failure) {
      toastError(failure);
    }
  }, [show]);

  useEffect(() => {
    void load();
  }, [load]);

  if (!status || !draft) {
    return (
      <div className="card panel">
        <div className="loading">Loading…</div>
      </div>
    );
  }

  const rateLimit = rateLimitOfDraft(draft.rateLimit);
  const rules = {
    allow: parseNetworks(draft.allow),
    deny: parseNetworks(draft.deny),
    console_allow: parseNetworks(draft.consoleAllow),
    rate_limit: rateLimit,
  };
  const shutsYouOut = verdictAtConsole(rules, status.your_address) === "refused";
  const limitProblem = rateLimit ? rateLimitProblem(rateLimit, status.rate_limit_bounds) : null;
  const hasRules =
    status.rules.allow.length + status.rules.deny.length + status.rules.console_allow.length > 0 ||
    Boolean(status.rules.rate_limit);
  const setRateLimit = (change: Partial<RateLimitDraft>) =>
    setDraft({ ...draft, rateLimit: { ...draft.rateLimit, ...change } });
  const bounds = status.rate_limit_bounds;

  const failed = (failure: unknown) => {
    if ((addressesWouldRefuseYou(failure) || proxyFailure(failure)) && failure instanceof Error) setError(failure.message);
    else toastError(failure);
  };

  const save = async () => {
    setBusy(true);
    setError(null);
    try {
      show(await api.operator.security.setAddresses(rules));
      toast("Address rules saved and loaded into the proxy");
    } catch (failure) {
      failed(failure);
    } finally {
      setBusy(false);
    }
  };

  const clear = async () => {
    setBusy(true);
    setError(null);
    try {
      await api.operator.security.clearAddresses();
      toast("Address rules cleared");
      await load();
    } catch (failure) {
      failed(failure);
    } finally {
      setBusy(false);
    }
  };

  const reload = async () => {
    setBusy(true);
    setError(null);
    try {
      show(await api.operator.security.reloadProxy());
      toast("The proxy was loaded with the stored rules");
    } catch (failure) {
      failed(failure);
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="card panel stack">
      <div className="panel-head">
        <h2>Addresses</h2>
      </div>
      <p className="muted" style={{ margin: 0 }}>
        {ADDRESS_SCOPE_NOTICE}
      </p>
      {!status.configured ? (
        <div className="notice">
          <Icon name="shield" />
          <span>
            Address rules are unavailable: this server has no TLS proxy to load them into (SIPHON_PBX_PROXY_DIR,
            set by the TLS layer).
          </span>
        </div>
      ) : (
        <>
          <div className="notice">
            <Icon name="shield" />
            <span>
              {describeAddresses(status.rules)} You are connecting from{" "}
              <span className="mono">{status.your_address}</span>.
            </span>
          </div>
          <Field label="Allow only these networks" hint="Networks in CIDR form such as 192.0.2.0/24, or single addresses. Empty allows every address. Applies to every site and to SIP over TLS.">
            <textarea
              className="textarea mono"
              rows={2}
              value={draft.allow}
              onChange={(event) => setDraft({ ...draft, allow: event.target.value })}
              placeholder="192.0.2.0/24, 2001:db8::/32"
              spellCheck={false}
            />
          </Field>
          <Field label="Deny these networks" hint="A denied network is refused everywhere, whatever an allow list says.">
            <textarea
              className="textarea mono"
              rows={2}
              value={draft.deny}
              onChange={(event) => setDraft({ ...draft, deny: event.target.value })}
              spellCheck={false}
            />
          </Field>
          <Field label="Console only from these networks" hint={`Applies at ${status.console_host} alone; organisations' sites and SIP are not affected. Empty allows every address the lists above do.`}>
            <textarea
              className="textarea mono"
              rows={2}
              value={draft.consoleAllow}
              onChange={(event) => setDraft({ ...draft, consoleAllow: event.target.value })}
              spellCheck={false}
            />
          </Field>
          <SwitchRow
            label="Limit requests per address"
            hint={`Past the limit an address is answered 429 with Retry-After on every site, the console included; SIP over TLS is not limited. An IPv6 address counts with the rest of its /${bounds.ipv6_prefix}. Everyone behind one address, such as an office, shares its limit.`}
            on={draft.rateLimit.on}
            onChange={(on) => setRateLimit({ on })}
          />
          {draft.rateLimit.on ? (
            <div className="row" style={{ gap: 12, alignItems: "flex-start" }}>
              <Field label="Requests" hint={`At least ${bounds.min_events}, and ${bounds.min_events_per_minute} a minute.`}>
                <input
                  className="input mono"
                  inputMode="numeric"
                  value={draft.rateLimit.events}
                  onChange={(event) => setRateLimit({ events: event.target.value })}
                />
              </Field>
              <Field label="In any (seconds)" hint={`${bounds.min_window_seconds} to ${bounds.max_window_seconds}.`}>
                <input
                  className="input mono"
                  inputMode="numeric"
                  value={draft.rateLimit.windowSeconds}
                  onChange={(event) => setRateLimit({ windowSeconds: event.target.value })}
                />
              </Field>
            </div>
          ) : null}
          {limitProblem ? (
            <div className="notice warn">
              <Icon name="warning" />
              <span>{limitProblem}</span>
            </div>
          ) : null}
          {shutsYouOut ? (
            <div className="notice warn">
              <Icon name="warning" />
              <span>These rules would refuse {status.your_address}, the address you are connecting from, so they cannot be saved from here.</span>
            </div>
          ) : null}
          {error ? (
            <div className="notice crit">
              <Icon name="warning" />
              <span>{error}</span>
            </div>
          ) : null}
        </>
      )}
      {status.configured ? (
        <div className="panel-foot" style={{ alignItems: "center" }}>
          <button className="btn" type="button" disabled={busy} onClick={() => void reload()} style={{ marginRight: "auto" }}>
            Reload proxy
          </button>
          <button className="btn" type="button" disabled={busy || !hasRules} onClick={() => setConfirming(true)}>
            Clear rules
          </button>
          <button
            className="btn primary"
            type="button"
            disabled={busy || shutsYouOut || limitProblem !== null}
            onClick={() => void save()}
          >
            {busy ? "Saving…" : "Save"}
          </button>
        </div>
      ) : null}
      {confirming ? (
        <Confirm
          title="Clear every address rule?"
          message="Every address may reach this deployment and its console again, SIP over TLS included, and the rate limit is removed."
          confirm="Clear rules"
          onConfirm={() => void clear()}
          onClose={() => setConfirming(false)}
        />
      ) : null}
    </div>
  );
}

function CertificateCard() {
  const [status, setStatus] = useState<CertificateStatus | null>(null);
  const [draft, setDraft] = useState<CertificateDraft | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [confirming, setConfirming] = useState(false);

  const show = useCallback((loaded: CertificateStatus) => {
    setStatus(loaded);
    setDraft(certificateDraftOf(loaded.wildcard));
  }, []);

  const load = useCallback(async () => {
    try {
      show(await api.operator.security.certificate());
    } catch (failure) {
      toastError(failure);
    }
  }, [show]);

  useEffect(() => {
    void load();
  }, [load]);

  if (!status || !draft) {
    return (
      <div className="card panel">
        <div className="loading">Loading…</div>
      </div>
    );
  }

  const stored = status.wildcard;
  const problem = certificateProblem(draft, stored, status.console_host);
  const sameProvider = stored?.provider === draft.provider;
  const keepHint = (what: string) => (sameProvider ? `Leave empty to keep the stored ${what}.` : undefined);
  const set = (change: Partial<CertificateDraft>) => setDraft({ ...draft, ...change });

  const failed = (failure: unknown) => {
    if ((proxyFailure(failure) || isInvalid(failure)) && failure instanceof Error) setError(failure.message);
    else toastError(failure);
  };

  const save = async () => {
    setBusy(true);
    setError(null);
    try {
      show(await api.operator.security.setCertificate(writtenOf(draft)));
      toast("Wildcard certificate saved and loaded into the proxy");
    } catch (failure) {
      failed(failure);
    } finally {
      setBusy(false);
    }
  };

  const clear = async () => {
    setBusy(true);
    setError(null);
    try {
      await api.operator.security.clearCertificate();
      toast("Wildcard certificate removed");
      await load();
    } catch (failure) {
      failed(failure);
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="card panel stack">
      <div className="panel-head">
        <h2>Certificate</h2>
      </div>
      <p className="muted" style={{ margin: 0 }}>
        One wildcard certificate for every organisation&apos;s hostname under a base you own, obtained through your
        DNS provider, so their names never appear in the public certificate transparency logs.
      </p>
      {!status.configured ? (
        <div className="notice">
          <Icon name="shield" />
          <span>
            A wildcard certificate is unavailable: this server has no TLS proxy to load it into (SIPHON_PBX_PROXY_DIR,
            set by the TLS layer).
          </span>
        </div>
      ) : (
        <>
          <div className="notice">
            <Icon name="shield" />
            <span>{describeCertificate(status)}</span>
          </div>
          {stored ? (
            <div className="notice">
              <Icon name="lock" />
              <span>{status.issuance}</span>
            </div>
          ) : null}
          <Field label="Base" hint={dnsRecordsNotice(draft.base)}>
            <input
              className="input mono"
              value={draft.base}
              onChange={(event) => set({ base: event.target.value })}
              placeholder="pbx.example.com"
              spellCheck={false}
            />
          </Field>
          <Field label="DNS provider" hint={providerNotice(draft.provider)}>
            <select
              className="input"
              value={draft.provider}
              onChange={(event) => set({ provider: event.target.value as DnsProviderKind })}
            >
              <option value="cloudflare">Cloudflare</option>
              <option value="route53">Amazon Route 53</option>
            </select>
          </Field>
          {draft.provider === "route53" ? (
            <>
              <Field label="Region">
                <input
                  className="input mono"
                  value={draft.region}
                  onChange={(event) => set({ region: event.target.value })}
                  placeholder="us-east-1"
                  spellCheck={false}
                />
              </Field>
              <Field label="Access key id">
                <input
                  className="input mono"
                  value={draft.accessKeyId}
                  onChange={(event) => set({ accessKeyId: event.target.value })}
                  spellCheck={false}
                  autoComplete="off"
                />
              </Field>
              <Field label="Secret access key" hint={stored?.provider === "route53" && stored.access_key_id === draft.accessKeyId.trim() ? keepHint("secret access key") : undefined}>
                <input
                  className="input mono"
                  type="password"
                  value={draft.secretAccessKey}
                  onChange={(event) => set({ secretAccessKey: event.target.value })}
                  autoComplete="new-password"
                />
              </Field>
              <Field label="Hosted zone id" hint="Optional. Spares the proxy looking the zone up by name.">
                <input
                  className="input mono"
                  value={draft.hostedZoneId}
                  onChange={(event) => set({ hostedZoneId: event.target.value })}
                  spellCheck={false}
                />
              </Field>
            </>
          ) : (
            <>
              <Field label="API token" hint={keepHint("token")}>
                <input
                  className="input mono"
                  type="password"
                  value={draft.apiToken}
                  onChange={(event) => set({ apiToken: event.target.value })}
                  autoComplete="new-password"
                />
              </Field>
              <Field label="Zone token" hint={stored?.zone_token_stored && sameProvider ? "Optional. Leave empty to keep the stored one." : "Optional."}>
                <input
                  className="input mono"
                  type="password"
                  value={draft.zoneToken}
                  onChange={(event) => set({ zoneToken: event.target.value })}
                  autoComplete="new-password"
                />
              </Field>
              {stored?.zone_token_stored && sameProvider ? (
                <SwitchRow
                  label="Remove the stored zone token"
                  hint="The API token alone then reads and edits the zone."
                  on={draft.removeZoneToken}
                  onChange={(removeZoneToken) => set({ removeZoneToken })}
                />
              ) : null}
            </>
          )}
          {error ? (
            <div className="notice crit">
              <Icon name="warning" />
              <span>{error}</span>
            </div>
          ) : null}
        </>
      )}
      {status.configured ? (
        <div className="panel-foot" style={{ alignItems: "center" }}>
          <span className="faint" style={{ marginRight: "auto", fontSize: 12.5 }}>
            {problem ?? ""}
          </span>
          <button className="btn" type="button" disabled={busy || !stored} onClick={() => setConfirming(true)}>
            Remove
          </button>
          <button className="btn primary" type="button" disabled={busy || problem !== null} onClick={() => void save()}>
            {busy ? "Saving…" : "Save"}
          </button>
        </div>
      ) : null}
      {confirming ? (
        <Confirm
          title="Remove the wildcard certificate?"
          message="Every name under the base gets a certificate of its own again on its next visit, and each appears in the public certificate transparency logs."
          confirm="Remove"
          onConfirm={() => void clear()}
          onClose={() => setConfirming(false)}
        />
      ) : null}
    </div>
  );
}

/** A 422 from the server: a base or a credential that is not one, said without repeating the credential. */
function isInvalid(failure: unknown): boolean {
  return failure instanceof ApiError && failure.status === 422;
}
