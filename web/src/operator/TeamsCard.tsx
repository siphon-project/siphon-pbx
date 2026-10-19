// An organisation's Microsoft Teams subdomain, as the operator gives it. The name has to be in DNS and on
// the SBC certificate, neither of which the organisation controls, so it is the operator's; which extension
// rings which Teams user is the organisation's own, on its Teams page.

import { useEffect, useState } from "react";
import { api } from "../api/client";
import type { OrganisationRecord, TeamsDeployment } from "../api/types";
import { Field } from "../components/Fields";
import { Icon } from "../components/Icon";
import { toast, toastError } from "../components/Toasts";
import { carrierCommand, certificateNames, derivedTrunk, toTeamsLabel } from "../teams";

export function TeamsCard({
  id,
  record,
  onRecord,
}: {
  id: string;
  record: OrganisationRecord;
  onRecord: (updated: OrganisationRecord) => void;
}) {
  const [deployment, setDeployment] = useState<TeamsDeployment | null>(null);

  useEffect(() => {
    let active = true;
    api.operator.teams().then(
      (loaded) => {
        if (active) setDeployment(loaded);
      },
      (error) => {
        if (active) toastError(error);
      },
    );
    return () => {
      active = false;
    };
  }, []);

  if (!deployment) {
    return (
      <div className="card panel stack">
        <div className="panel-head">
          <h2>Microsoft Teams</h2>
        </div>
        <span className="muted">Loading…</span>
      </div>
    );
  }
  return <TeamsConnectionCard id={id} record={record} deployment={deployment} onRecord={onRecord} />;
}

/** The card once the deployment is known. */
export function TeamsConnectionCard({
  id,
  record,
  deployment,
  onRecord,
}: {
  id: string;
  record: OrganisationRecord;
  deployment: TeamsDeployment;
  onRecord: (updated: OrganisationRecord) => void;
}) {
  const [label, setLabel] = useState(record.teams_label ?? "");
  const [busy, setBusy] = useState(false);

  useEffect(() => setLabel(record.teams_label ?? ""), [record.teams_label]);

  const base = deployment.sbc_fqdn;
  const typed = label.trim() ? toTeamsLabel(label) : null;
  const invalid = label.trim() !== "" && typed === null;
  const changed = !invalid && typed !== record.teams_label;
  const fqdn = derivedTrunk(record.teams_label, base);
  const carrier = carrierCommand(deployment);

  const save = async (next: string | null) => {
    setBusy(true);
    try {
      const updated = next
        ? await api.operator.organisations.setTeamsLabel(id, next)
        : await api.operator.organisations.clearTeamsLabel(id);
      onRecord(updated);
      toast(next && base ? `Connected to Teams as ${next}.${base}` : "Teams subdomain removed");
    } catch (error) {
      toastError(error);
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="card panel stack">
      <div className="panel-head">
        <h2>Microsoft Teams</h2>
      </div>
      {!deployment.enabled || !base ? (
        <>
          <div className="notice">
            <Icon name="warning" />
            <span>
              This deployment is not a Teams Direct Routing SBC. Set SIPHON_PBX_TEAMS_SBC_FQDN and the
              certificate, with the Teams compose layer, before connecting an organisation.
            </span>
          </div>
          {record.teams_label ? (
            <div className="panel-foot">
              <span className="muted">
                Subdomain <span className="mono">{record.teams_label}</span> is kept but reaches nothing.
              </span>
              <button className="btn" type="button" disabled={busy} onClick={() => void save(null)}>
                Remove subdomain
              </button>
            </div>
          ) : null}
        </>
      ) : (
        <>
          <p className="muted" style={{ margin: 0 }}>
            The organisation is a derived trunk of this SBC in its own Microsoft 365 tenant, named by a subdomain of{" "}
            <span className="mono">{base}</span>. No two organisations can share one. Its administrator binds
            extensions to Teams users on the organisation's Teams page.
          </p>
          <Field
            label="Subdomain"
            hint={
              invalid
                ? "One name of letters, digits and hyphens, such as office."
                : typed
                  ? `${typed}.${base}`
                  : "Empty takes the organisation off Teams."
            }
          >
            <input
              className={invalid ? "input mono invalid" : "input mono"}
              placeholder="office"
              value={label}
              onChange={(event) => setLabel(event.target.value)}
              spellCheck={false}
              aria-label="Teams subdomain"
            />
          </Field>
          <div className="panel-foot">
            <button className="btn" type="button" disabled={!changed || busy} onClick={() => void save(typed)}>
              {busy ? "Saving…" : !changed ? "Saved" : typed ? "Save subdomain" : "Remove subdomain"}
            </button>
          </div>
          {fqdn ? (
            <div className="stack-tight">
              <span className="section-title">What you set up</span>
              <dl className="review">
                <dt>Derived trunk</dt>
                <dd className="mono">{fqdn}</dd>
                <dt>DNS</dt>
                <dd>
                  An A or AAAA record for <span className="mono">{fqdn}</span> at this SBC's public address, or a
                  CNAME to <span className="mono">{base}</span>. The organisation will also send you a TXT record
                  (MS=ms…) for <span className="mono">{fqdn}</span>: Microsoft 365 checks it before the domain can
                  be used.
                </dd>
              </dl>
            </div>
          ) : null}
          <div className="stack-tight">
            <span className="section-title">For the whole deployment</span>
            <dl className="review">
              <dt>Certificate</dt>
              <dd>
                It must name both{" "}
                {certificateNames(base).map((name, index) => (
                  <span key={name}>
                    {index > 0 ? " and " : null}
                    <span className="mono">{name}</span>
                  </span>
                ))}
                : a wildcard does not cover the base itself, which Microsoft's OPTIONS use.
              </dd>
              <dt>Carrier trunk</dt>
              <dd className="stack-tight">
                <span>Run once, in your own Microsoft 365 tenant as the carrier, in Teams PowerShell:</span>
                {carrier ? <code className="mono command-line">{carrier}</code> : null}
              </dd>
            </dl>
          </div>
        </>
      )}
    </div>
  );
}
