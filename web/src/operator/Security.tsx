// The deployment's own security settings, at the console. One card per setting: the country and network
// rules here, with the proxy's address rules and the wildcard certificate to join them.

import { useCallback, useEffect, useState } from "react";
import { api } from "../api/client";
import type { GeoStatus } from "../api/types";
import { Field } from "../components/Fields";
import { Icon } from "../components/Icon";
import { Confirm } from "../components/Modal";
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
      <div className="page stack" style={{ maxWidth: 760 }}>
        <GeoCard />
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
