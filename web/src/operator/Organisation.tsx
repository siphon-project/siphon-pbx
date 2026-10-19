// One organisation, as the operator runs it: the hostnames it opens at, the invite that brings in its
// first administrator, and its name and time zone.

import { type FormEvent, useEffect, useState } from "react";
import { ApiError, api } from "../api/client";
import type { Invitation, Organisation, OrganisationRecord, ViewLink } from "../api/types";
import { Field } from "../components/Fields";
import { Icon } from "../components/Icon";
import { Confirm } from "../components/Modal";
import { Empty, Topbar } from "../components/Page";
import { toast, toastError } from "../components/Toasts";
import { externalRefIsOpen, readExternalRef } from "../externalRef";
import { day } from "../format";
import { inviteNotice } from "../invites";
import { toHostname } from "../hostname";
import { Link } from "../router";
import { timeZones } from "../timezones";
import { ImsCard } from "./ImsCard";

const EMAIL = /^[^@\s]+@[^@\s]+$/;

export function OrganisationPage({ id }: { id: string }) {
  const [record, setRecord] = useState<OrganisationRecord | null>(null);
  const [missing, setMissing] = useState(false);
  const [settings, setSettings] = useState<Organisation>({ name: "", time_zone: "UTC" });
  const [hostname, setHostname] = useState("");
  const [removing, setRemoving] = useState<string | null>(null);
  const [refusal, setRefusal] = useState<string | null>(null);
  const [email, setEmail] = useState("");
  const [invitation, setInvitation] = useState<Invitation | null>(null);
  const [wayIn, setWayIn] = useState<ViewLink | null>(null);
  const [sipDomain, setSipDomain] = useState("");
  const [changingDomain, setChangingDomain] = useState(false);
  const [externalRef, setExternalRef] = useState("");
  const [busy, setBusy] = useState<"settings" | "hostname" | "invite" | "sip" | "ref" | "enter" | null>(null);

  const show = (updated: OrganisationRecord) => {
    setRecord(updated);
    setSettings({ name: updated.name, time_zone: updated.time_zone });
    setSipDomain(updated.sip_domain ?? "");
    setExternalRef(updated.external_ref ?? "");
  };

  useEffect(() => {
    let active = true;
    api.operator.organisations.get(id).then(
      (loaded) => {
        if (!active) return;
        setRecord(loaded);
        setSettings({ name: loaded.name, time_zone: loaded.time_zone });
        setSipDomain(loaded.sip_domain ?? "");
        setExternalRef(loaded.external_ref ?? "");
      },
      (error) => {
        if (!active) return;
        if (error instanceof ApiError && error.status === 404) setMissing(true);
        else toastError(error);
      },
    );
    return () => {
      active = false;
    };
  }, [id]);

  if (missing) {
    return (
      <>
        <Topbar title="Organisation" />
        <div className="page">
          <div className="card">
            <Empty title="No such organisation">
              <Link to="/organisations">All organisations</Link>
            </Empty>
          </div>
        </div>
      </>
    );
  }
  if (!record) {
    return (
      <>
        <Topbar title="Organisation" />
        <div className="loading">Loading…</div>
      </>
    );
  }

  const typed = hostname.trim() ? toHostname(hostname) : null;
  const changed = settings.name !== record.name || settings.time_zone !== record.time_zone;
  const canCopy = window.isSecureContext && typeof navigator.clipboard?.writeText === "function";
  const domainValue = sipDomain.trim() ? toHostname(sipDomain) : null;
  const invalidDomain = sipDomain.trim() !== "" && domainValue === null;
  const domainChanged = !invalidDomain && domainValue !== record.sip_domain;
  const typedRef = readExternalRef(externalRef);
  const refOpen = externalRefIsOpen(record);
  const refReady = refOpen && typedRef.problem === null && typedRef.value !== null;

  const saveExternalRef = async () => {
    if (typedRef.value === null) return;
    setBusy("ref");
    try {
      show(await api.operator.organisations.setExternalRef(id, typedRef.value));
      toast(`External reference set to ${typedRef.value}`);
    } catch (error) {
      toastError(error);
    } finally {
      setBusy(null);
    }
  };

  const saveDomain = async () => {
    setBusy("sip");
    try {
      show(await api.operator.organisations.setSipDomain(id, domainValue));
      toast(domainValue ? `SIP domain set to ${domainValue}` : "SIP domain removed");
    } catch (error) {
      toastError(error);
    } finally {
      setBusy(null);
    }
  };

  const addHostname = async (event: FormEvent) => {
    event.preventDefault();
    if (!typed) return;
    setBusy("hostname");
    try {
      show(await api.operator.organisations.addHostname(id, typed));
      setHostname("");
      toast(`${typed} added`);
    } catch (error) {
      toastError(error);
    } finally {
      setBusy(null);
    }
  };

  const removeHostname = async (name: string) => {
    setRefusal(null);
    try {
      await api.operator.organisations.removeHostname(id, name);
      show(await api.operator.organisations.get(id));
      toast(`${name} removed`);
    } catch (error) {
      // A refused removal (the first hostname, while passkeys are made for it) is said beside the hostnames,
      // where it stays until the next attempt.
      if (error instanceof ApiError && error.status === 409) setRefusal(error.message);
      else toastError(error);
    }
  };

  /// Make the one-time link into the organisation. It is not followed for the operator: it opens on the
  /// organisation's own hostname, and the operator decides whether to go there.
  const enter = async () => {
    setBusy("enter");
    try {
      setWayIn(await api.operator.organisations.view(id));
    } catch (error) {
      toastError(error);
    } finally {
      setBusy(null);
    }
  };

  const invite = async (event: FormEvent) => {
    event.preventDefault();
    setBusy("invite");
    try {
      const issued = await api.operator.organisations.invite(id, email.trim());
      setInvitation(issued);
      setEmail("");
      show(await api.operator.organisations.get(id));
    } catch (error) {
      toastError(error);
    } finally {
      setBusy(null);
    }
  };

  const copy = async (link: string) => {
    try {
      await navigator.clipboard.writeText(link);
      toast("Invite link copied");
    } catch (error) {
      toastError(error);
    }
  };

  const save = async () => {
    setBusy("settings");
    try {
      show(await api.operator.organisations.update(id, { name: settings.name.trim(), time_zone: settings.time_zone }));
      toast("Organisation saved");
    } catch (error) {
      toastError(error);
    } finally {
      setBusy(null);
    }
  };

  const notice = invitation ? inviteNotice(invitation, day(invitation.expires_at)) : null;

  return (
    <>
      <Topbar title={record.name} note={<Link to="/organisations">All organisations</Link>} />
      <div className="page">
        <div className="split">
          <div className="stack">
            <div className="card panel stack">
              <div className="panel-head">
                <h2>Hostnames</h2>
              </div>
              <p className="muted" style={{ margin: 0 }}>
                The organisation's people open siphon-pbx at these addresses, and only there. Point each name at this
                siphon-pbx in DNS.
              </p>
              {record.hostnames.length ? (
                <div className="stack-tight">
                  {record.hostnames.map((name) => (
                    <div key={name} className="list-row">
                      <Icon name="server" size={15} />
                      <span className="mono">{name}</span>
                      <button className="link danger" type="button" style={{ marginLeft: "auto" }} onClick={() => setRemoving(name)}>
                        Remove
                      </button>
                    </div>
                  ))}
                </div>
              ) : (
                <div className="notice warn">
                  <Icon name="warning" />
                  <span>No hostname yet: nobody can open this organisation, and its administrator cannot be invited.</span>
                </div>
              )}
              {refusal ? (
                <div className="notice warn" role="alert">
                  <Icon name="warning" />
                  <span>{refusal}</span>
                </div>
              ) : null}
              <form className="stack-tight" onSubmit={addHostname}>
                <div className="row">
                  <input
                    className={hostname.trim() && !typed ? "input mono invalid" : "input mono"}
                    placeholder="office.example.com"
                    value={hostname}
                    onChange={(event) => setHostname(event.target.value)}
                    aria-label="Hostname"
                    spellCheck={false}
                  />
                  <button className="btn" type="submit" disabled={!typed || busy === "hostname"}>
                    <Icon name="plus" size={14} strokeWidth={1.8} />
                    Add
                  </button>
                </div>
                {hostname.trim() && !typed ? <span className="hint">A name such as office.example.com, without a port or a path.</span> : null}
              </form>
            </div>

            <div className="card panel stack">
              <div className="panel-head">
                <h2>Administrator</h2>
              </div>
              {record.has_administrator ? (
                <div className="notice ok">
                  <Icon name="check" />
                  <span>Set up by its administrator, who runs everything else at the organisation's own address.</span>
                </div>
              ) : record.hostnames.length === 0 ? (
                <div className="notice warn">
                  <Icon name="warning" />
                  <span>Add a hostname first: the invite is accepted there.</span>
                </div>
              ) : (
                <>
                  <p className="muted" style={{ margin: 0 }}>
                    Invite the person who sets the organisation up. The link opens setup at{" "}
                    <span className="mono">{record.hostnames[0]}</span>, works once and expires after seven days. It is
                    emailed to them when the default mail server is set up, and shown here once either way.
                  </p>
                  {invitation && notice ? (
                    <div className="stack-tight">
                      <div className={`notice ${notice.tone}`} role={notice.tone === "warn" ? "alert" : undefined}>
                        <Icon name={notice.icon} />
                        <span>{notice.text}</span>
                      </div>
                      <div className="row">
                        <input className="input mono" readOnly value={invitation.link} onFocus={(event) => event.currentTarget.select()} aria-label="Invite link" />
                        {canCopy ? (
                          <button className="btn" type="button" onClick={() => void copy(invitation.link)}>
                            Copy
                          </button>
                        ) : null}
                      </div>
                    </div>
                  ) : record.open_invite ? (
                    <div className="notice info">
                      <Icon name="lock" />
                      <span>
                        An invite for {record.open_invite.email} is open until {day(record.open_invite.expires_at)}. Its link
                        was shown when it was issued; issuing another makes it stop working.
                      </span>
                    </div>
                  ) : null}
                  <form className="row" onSubmit={invite}>
                    <input
                      className="input"
                      type="email"
                      placeholder="admin@example.com"
                      value={email}
                      onChange={(event) => setEmail(event.target.value)}
                      aria-label="The administrator's e-mail address"
                    />
                    <button className="btn primary" type="submit" disabled={!EMAIL.test(email.trim()) || busy === "invite"}>
                      {record.open_invite ? "Invite again" : "Invite"}
                    </button>
                  </form>
                </>
              )}
            </div>
          </div>

          <div className="stack">
            {/* Acting as the organisation. Deliberately not a link the operator is sent down automatically:
                entering somebody else's organisation is a decision, and the link says plainly what it does,
                what it cannot do there, and how long it lasts. */}
            {record.has_administrator && record.hostnames.length > 0 ? (
              <div className="card panel stack">
                <div className="panel-head">
                  <h2>Act as this organisation</h2>
                </div>
                <p className="muted" style={{ margin: 0 }}>
                  Open the organisation's own app as yourself and change what they can change. Every change is written
                  into their audit log under your name. You cannot delete anything, issue or revoke any credential, or
                  open a recording, a transcript or a summary. The session lasts 30 minutes and ends when you sign out.
                </p>
                {wayIn ? (
                  <div className="stack-tight">
                    <div className="notice info">
                      <Icon name="lock" />
                      <span>
                        This link works once, until {day(wayIn.expires_at)}, and is not shown again. It opens at{" "}
                        <span className="mono">{record.hostnames[0]}</span>.
                      </span>
                    </div>
                    <div className="row">
                      <input
                        className="input mono"
                        readOnly
                        value={wayIn.link}
                        onFocus={(event) => event.currentTarget.select()}
                        aria-label="Link into the organisation"
                      />
                      {canCopy ? (
                        <button className="btn" type="button" onClick={() => void copy(wayIn.link)}>
                          Copy
                        </button>
                      ) : null}
                      <a className="btn primary" href={wayIn.link} rel="noreferrer">
                        Open
                      </a>
                    </div>
                  </div>
                ) : (
                  <div className="panel-foot">
                    <button className="btn" type="button" disabled={busy === "enter"} onClick={() => void enter()}>
                      <Icon name="shield" />
                      {busy === "enter" ? "Making a link…" : "Make a link"}
                    </button>
                  </div>
                )}
              </div>
            ) : null}

            <div className="card panel stack">
              <div className="panel-head">
                <h2>Organisation</h2>
              </div>
              <Field label="Name">
                <input className="input" value={settings.name} onChange={(event) => setSettings({ ...settings, name: event.target.value })} />
              </Field>
              <Field label="Time zone" hint="New schedules start in this zone. Its administrator can change it too.">
                <select className="select" value={settings.time_zone} onChange={(event) => setSettings({ ...settings, time_zone: event.target.value })}>
                  {timeZones(settings.time_zone).map((zone) => (
                    <option key={zone} value={zone}>
                      {zone}
                    </option>
                  ))}
                </select>
              </Field>
              <div className="panel-foot">
                <button
                  className={record.has_administrator ? "btn primary" : "btn"}
                  type="button"
                  disabled={!changed || !settings.name.trim() || busy === "settings"}
                  onClick={() => void save()}
                >
                  {busy === "settings" ? "Saving…" : changed ? "Save changes" : "Saved"}
                </button>
              </div>
            </div>

            <div className="card panel stack">
              <div className="panel-head">
                <h2>SIP domain</h2>
              </div>
              <p className="muted" style={{ margin: 0 }}>
                The domain the organisation's phones register in. Each phone's password is made for it, so changing it
                means a new password for every phone.
              </p>
              <Field label="Domain" hint={invalidDomain ? "A name such as office.example.com, without a port or a path." : undefined}>
                <input
                  className={invalidDomain ? "input mono invalid" : "input mono"}
                  placeholder="office.example.com"
                  value={sipDomain}
                  onChange={(event) => setSipDomain(event.target.value)}
                  spellCheck={false}
                />
              </Field>
              <div className="panel-foot">
                <button
                  className="btn"
                  type="button"
                  disabled={!domainChanged || busy === "sip"}
                  onClick={() => (record.sip_domain ? setChangingDomain(true) : void saveDomain())}
                >
                  {busy === "sip" ? "Saving…" : !domainChanged ? "Saved" : domainValue ? "Save domain" : "Remove domain"}
                </button>
              </div>
            </div>

            <div className="card panel stack">
              <div className="panel-head">
                <h2>External reference</h2>
              </div>
              <p className="muted" style={{ margin: 0 }}>
                Your own identifier for this organisation, from your own systems. No two organisations can share one, and
                once it is set it is neither changed nor removed, because your systems find the organisation by it. A voice
                bot set to be told whose call it is receives it with every call.
              </p>
              {refOpen ? (
                <>
                  <Field label="Reference" hint={typedRef.problem ?? undefined}>
                    <input
                      className={typedRef.problem ? "input mono invalid" : "input mono"}
                      placeholder="CUST-0042"
                      value={externalRef}
                      onChange={(event) => setExternalRef(event.target.value)}
                      spellCheck={false}
                    />
                  </Field>
                  <div className="panel-foot">
                    <button className="btn" type="button" disabled={!refReady || busy === "ref"} onClick={() => void saveExternalRef()}>
                      {busy === "ref" ? "Saving…" : "Set reference"}
                    </button>
                  </div>
                </>
              ) : (
                <dl className="review">
                  <dt>Reference</dt>
                  <dd className="mono">{record.external_ref}</dd>
                </dl>
              )}
            </div>

            <ImsCard id={id} record={record} onRecord={show} />
          </div>
        </div>
      </div>
      {changingDomain ? (
        <Confirm
          title={domainValue ? `Change the SIP domain to ${domainValue}?` : "Remove the SIP domain?"}
          message="Every phone of this organisation stops registering until it gets a new password, which its administrator sets on the Extensions page."
          confirm={domainValue ? "Change domain" : "Remove domain"}
          onConfirm={() => void saveDomain()}
          onClose={() => setChangingDomain(false)}
        />
      ) : null}
      {removing ? (
        <Confirm
          title={`Remove ${removing}?`}
          message={
            <>
              {record.hostnames.length === 1
                ? "It is the organisation's last hostname: nobody can open the organisation until it has another. Its numbers keep taking calls."
                : `${removing} stops opening this organisation, and sessions started there stop working.`}
              {removing === record.hostnames[0]
                ? " It is the first hostname, which the organisation's passkeys are made for, so it is not removed while any passkey is made for it."
                : null}
            </>
          }
          confirm="Remove"
          onConfirm={() => void removeHostname(removing)}
          onClose={() => setRemoving(null)}
        />
      ) : null}
    </>
  );
}
