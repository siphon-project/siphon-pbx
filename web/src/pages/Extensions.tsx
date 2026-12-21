import { type FormEvent, useCallback, useEffect, useMemo, useState } from "react";
import { api } from "../api/client";
import type {
  CallForwarding,
  CredentialState,
  ExchangeSummary,
  Extension,
  ExtensionRegistration,
  ImsLineRegistrations,
  IssuedCredential,
  IssuedProvisioningLink,
  OrganisationUser,
} from "../api/types";
import { SipTrace } from "../components/Capture";
import { Field, Switch, SwitchRow } from "../components/Fields";
import { Icon } from "../components/Icon";
import { QrCodeImage } from "../components/QrCode";
import { Confirm, Modal } from "../components/Modal";
import { OrganisationOutboundHint, OutboundFlowSelect } from "../components/OutboundFlowSelect";
import { CallsIn } from "../components/CallsIn";
import { Devices } from "../components/Devices";
import { OwnNumberSelect } from "../components/OwnNumberSelect";
import { Empty, Topbar } from "../components/Page";
import { toast, toastError } from "../components/Toasts";
import { refresh, useDirectory } from "../directory";
import { Link } from "../router";
import { encodeQr } from "../qr";
import { ago, avatarTint, initials, until } from "../format";
import { callHandlingLabels } from "../callHandling";
import { organisationOutbound, useFlows } from "../outboundFlows";
import { registrationOff } from "../extensionRegistration";
import { accessLabel, deviceLabel, registeredDevices } from "../imsRegistration";
import { personLabel } from "../identityLink";
import { holds, missing, useAccess } from "../sections";
import { unavailable, useViewing } from "../view";

export function Extensions() {
  const directory = useDirectory();
  const viewing = useViewing();
  const access = useAccess();
  const [adding, setAdding] = useState(false);
  const [editing, setEditing] = useState<Extension | null>(null);
  const [removing, setRemoving] = useState<Extension | null>(null);
  const [rotating, setRotating] = useState<Extension | null>(null);
  const [revoking, setRevoking] = useState<Extension | null>(null);
  const [issued, setIssued] = useState<IssuedCredential | null>(null);
  const [provisioned, setProvisioned] = useState<{ extension: Extension; link: IssuedProvisioningLink } | null>(null);
  const [detail, setDetail] = useState<Extension | null>(null);
  const [unmailing, setUnmailing] = useState<Extension | null>(null);
  const [credentials, setCredentials] = useState<Map<string, CredentialState>>(new Map());
  const [registrations, setRegistrations] = useState<Map<string, ExtensionRegistration>>(new Map());
  const [imsLines, setImsLines] = useState<Map<string, ImsLineRegistrations>>(new Map());
  const [teamsNumbers, setTeamsNumbers] = useState<Map<string, string>>(new Map());
  const [arnaconIdentities, setArnaconIdentities] = useState<Map<string, string>>(new Map());
  const [filter, setFilter] = useState("");
  const [users, setUsers] = useState<OrganisationUser[]>([]);

  // Who can hold an extension: the organisation's users. A member hears the voicemail of what they hold.
  // The users are an administrator's alone, so for a member holding this section the holder is shown, not picked.
  const mayPickHolder = access.administrator;
  useEffect(() => {
    if (mayPickHolder) api.users.list().then((people) => setUsers(people.users), toastError);
  }, [mayPickHolder]);

  const setHolder = async (extension: Extension, holder: string | null) => {
    try {
      await api.extensions.setHolder(extension.number, holder);
      await refresh("extensions");
      const who = users.find((user) => user.id === holder);
      toast(who ? `${who.name} holds extension ${extension.number}` : `Nobody holds extension ${extension.number}`);
    } catch (error) {
      toastError(error);
    }
  };

  const setOutboundFlow = async (extension: Extension, flowId: string) => {
    try {
      await api.extensions.setOutboundFlow(extension.number, flowId || null);
      await refresh("extensions");
      toast(
        flowId
          ? `Calls from extension ${extension.number} run their own outbound flow`
          : `Calls from extension ${extension.number} run the organisation's outbound flow`,
      );
    } catch (error) {
      toastError(error);
    }
  };

  const setRegistration = async (extension: Extension, allowed: boolean) => {
    try {
      await api.extensions.setRegistration(extension.number, allowed);
      await refresh("extensions");
      toast(
        allowed
          ? `The phone of extension ${extension.number} can register again`
          : `The phone of extension ${extension.number} can no longer register`,
      );
    } catch (error) {
      toastError(error);
    }
  };

  const setDoNotDisturb = async (extension: Extension, on: boolean) => {
    try {
      await api.extensions.setDoNotDisturb(extension.number, on);
      await refresh("extensions");
      toast(on ? `Extension ${extension.number} is on do not disturb` : `Extension ${extension.number} takes calls again`);
    } catch (error) {
      toastError(error);
    }
  };

  const setWithholdCallerId = async (extension: Extension, on: boolean) => {
    try {
      await api.extensions.setWithholdCallerId(extension.number, on);
      await refresh("extensions");
      toast(on ? `Extension ${extension.number} withholds its number` : `Extension ${extension.number} shows its number`);
    } catch (error) {
      toastError(error);
    }
  };

  const setRejectAnonymous = async (extension: Extension, on: boolean) => {
    try {
      await api.extensions.setRejectAnonymous(extension.number, on);
      await refresh("extensions");
      toast(on ? `Extension ${extension.number} rejects anonymous callers` : `Extension ${extension.number} takes anonymous callers`);
    } catch (error) {
      toastError(error);
    }
  };

  const setForwarding = async (extension: Extension, forwarding: CallForwarding) => {
    try {
      await api.extensions.setForwarding(extension.number, forwarding);
      await refresh("extensions");
      toast(`Forwards of extension ${extension.number} saved`);
    } catch (error) {
      toastError(error);
    }
  };

  const setOutboundCallerId = async (extension: Extension, number: string) => {
    try {
      await api.extensions.setOutboundCallerId(extension.number, number || null);
      await refresh("extensions");
      toast(
        number
          ? `Calls from extension ${extension.number} show ${number}`
          : `Calls from extension ${extension.number} show the trunk's own number`,
      );
    } catch (error) {
      toastError(error);
    }
  };

  const loadCredentials = useCallback(() => {
    api.credentials.list().then((list) => setCredentials(new Map(list.map((entry) => [entry.number, entry]))), toastError);
  }, []);
  useEffect(loadCredentials, [loadCredentials]);

  // Registration is live state that changes without us acting, so poll it (a failed poll is ignored
  // rather than toasted every time).
  useEffect(() => {
    const load = () =>
      api.extensions.registrations().then(
        (list) => setRegistrations(new Map(list.map((entry) => [entry.number, entry]))),
        () => {},
      );
    load();
    const timer = window.setInterval(load, 30_000);
    return () => window.clearInterval(timer);
  }, []);

  // An IMS line's phones register to the IMS, and the S-CSCF tells this PBX each time; polled often, so a
  // handset switched on or off shows within seconds. An organisation without IMS lines gets an empty list.
  useEffect(() => {
    const load = () =>
      api.extensions.imsRegistrations().then(
        (list) => setImsLines(new Map(list.map((line) => [line.extension, line]))),
        () => {},
      );
    load();
    const timer = window.setInterval(load, 5_000);
    return () => window.clearInterval(timer);
  }, []);

  // Which extensions ring a Teams user instead of a phone. Bound on the Teams page; an organisation not
  // connected to Teams has none, so a failed read is ignored rather than toasted on every visit.
  // Teams is the integrations section's: without it the page does not ask.
  const mayReadTeams = holds(access, "integrations");
  useEffect(() => {
    if (!mayReadTeams) return;
    api.teams.get().then(
      (connection) => setTeamsNumbers(new Map(connection.lines.map((line) => [line.extension, line.number]))),
      () => {},
    );
  }, [mayReadTeams]);

  // Which extensions an Arnacon app identity calls as. Bound on the Arnacon page, the integrations section's
  // like Teams: without it the page does not ask, and a failed read is ignored.
  useEffect(() => {
    if (!mayReadTeams) return;
    api.arnacon.get().then(
      (connection) => setArnaconIdentities(new Map(connection.lines.map((line) => [line.extension, line.identity]))),
      () => {},
    );
  }, [mayReadTeams]);

  const shown = directory.extensions.filter((extension) => {
    const needle = filter.trim().toLowerCase();
    return !needle || extension.number.includes(needle) || extension.name.toLowerCase().includes(needle);
  });

  const remove = async (extension: Extension) => {
    try {
      await api.extensions.remove(extension.number);
      await refresh("extensions");
      loadCredentials();
      toast(`Extension ${extension.number} deleted`);
    } catch (error) {
      toastError(error);
    }
  };

  const issue = async (extension: Extension) => {
    try {
      setIssued(await api.credentials.issue(extension.number));
    } catch (error) {
      toastError(error);
    } finally {
      loadCredentials();
    }
  };

  const provision = async (extension: Extension) => {
    try {
      const link = await api.provisioning.issue(extension.number);
      setDetail(null);
      setProvisioned({ extension, link });
    } catch (error) {
      toastError(error);
    }
  };

  const addMailbox = async (extension: Extension) => {
    try {
      await api.extensions.createMailbox(extension.number);
      await refresh("extensions");
      await refresh("mailboxes");
      setDetail(null);
      toast(`Extension ${extension.number} has a mailbox of its own again`);
    } catch (error) {
      toastError(error);
    }
  };

  const removeMailbox = async (extension: Extension) => {
    if (!extension.mailbox) return;
    try {
      await api.mailboxes.remove(extension.mailbox);
      await refresh("extensions");
      await refresh("mailboxes");
      setDetail(null);
      toast(`Extension ${extension.number} no longer takes messages`);
    } catch (error) {
      toastError(error);
    }
  };

  const revoke = async (extension: Extension) => {
    try {
      await api.credentials.revoke(extension.number);
      toast(`Extension ${extension.number}'s phone can no longer register`);
    } catch (error) {
      toastError(error);
    } finally {
      loadCredentials();
    }
  };

  return (
    <>
      <Topbar
        title="Extensions"
        note={directory.loaded ? `${directory.extensions.length} extensions` : undefined}
        actions={
          <button className="btn primary" type="button" onClick={() => setAdding(true)}>
            <Icon name="plus" size={14} strokeWidth={1.8} />
            Add extensions
          </button>
        }
      />
      <div className="page stack">
        <div className="row">
          <span className="field" style={{ width: 260, position: "relative" }}>
            <input
              className="input"
              style={{ paddingLeft: 32 }}
              placeholder="Name or number"
              value={filter}
              onChange={(event) => setFilter(event.target.value)}
            />
            <span className="faint" style={{ position: "absolute", left: 10, top: 9, pointerEvents: "none" }}>
              <Icon name="search" size={15} />
            </span>
          </span>
        </div>
        <div className="card table-card">
          {!directory.loaded ? (
            <div className="loading">Loading…</div>
          ) : shown.length === 0 ? (
            <Empty title={directory.extensions.length ? "Nothing matches" : "No extensions yet"}>
              <span>Extensions are the internal numbers people and phones answer on.</span>
            </Empty>
          ) : (
            <table className="table">
              <thead>
                <tr>
                  <th>Person</th>
                  <th style={{ width: 120 }}>Extension</th>
                  <th style={{ width: 230 }}>Phone</th>
                  <th style={{ width: 120 }}>Status</th>
                  <th style={{ width: 130 }}>Voicemail</th>
                  <th style={{ width: 190 }}>Held by</th>
                  <th />
                </tr>
              </thead>
              <tbody>
                {shown.map((extension) => {
                  const credential = credentials.get(extension.number);
                  return (
                    <tr key={extension.number}>
                      <td>
                        <button type="button" className="rowlink" onClick={() => setDetail(extension)} title="SIP details">
                          <span className="avatar" style={avatarTint(extension.number)}>
                            {initials(extension.name)}
                          </span>
                          <span className="rowlink-name" style={{ fontWeight: 500 }}>
                            {extension.name}
                          </span>
                        </button>
                        {callHandlingLabels(extension).map((label) => (
                          <span key={label.text} className={`pill ${label.tone}`} style={{ marginLeft: 8 }} title={label.title}>
                            {label.text}
                          </span>
                        ))}
                        {teamsNumbers.has(extension.number) ? (
                          <span
                            className="pill idle"
                            style={{ marginLeft: 8 }}
                            title={`Rings ${teamsNumbers.get(extension.number)} in Microsoft Teams, and no phone`}
                          >
                            Teams
                          </span>
                        ) : null}
                        {arnaconIdentities.has(extension.number) ? (
                          <span
                            className="pill idle"
                            style={{ marginLeft: 8 }}
                            title={`Bound to the Arnacon app identity ${arnaconIdentities.get(extension.number)}`}
                          >
                            Arnacon
                          </span>
                        ) : null}
                      </td>
                      <td className="mono muted">{extension.number}</td>
                      <td>
                        <CredentialCell credential={credential} />
                      </td>
                      <td>
                        <RegistrationCell
                          extension={extension}
                          registration={registrations.get(extension.number)}
                          ims={imsLines.get(extension.number)}
                        />
                      </td>
                      <td className="muted">
                        {extension.mailbox ? "own mailbox" : <span className="faint">none</span>}
                      </td>
                      <td>
                        {mayPickHolder ? (
                          <select
                            className="select"
                            aria-label={`Who holds extension ${extension.number}`}
                            title="A member hears this extension's voicemail. An administrator hears every mailbox anyway."
                            value={extension.holder ?? ""}
                            onChange={(event) => void setHolder(extension, event.target.value || null)}
                          >
                            <option value="">Nobody</option>
                            {users.map((user) => (
                              <option key={user.id} value={user.id}>
                                {personLabel(user)}
                              </option>
                            ))}
                          </select>
                        ) : (
                          <span className="faint" title="Administrators choose who holds an extension.">
                            {extension.holder ? "held" : "nobody"}
                          </span>
                        )}
                      </td>
                      <td className="actions">
                        <button
                          className="link"
                          type="button"
                          {...unavailable(viewing, "secret")}
                          onClick={() => (credential ? setRotating(extension) : void issue(extension))}
                        >
                          {credential ? "New password" : "Set password"}
                        </button>
                        {credential ? (
                          <button
                            className="link danger"
                            type="button"
                            style={{ marginLeft: 14 }}
                            {...unavailable(viewing, "secret")}
                            onClick={() => setRevoking(extension)}
                          >
                            Revoke
                          </button>
                        ) : null}
                        {/* Renaming is an ordinary change, so it stays available: the carve-outs are the
                            password beside it and the deletion after it, not the extension itself. */}
                        <button className="link" type="button" style={{ marginLeft: 14 }} onClick={() => setEditing(extension)}>
                          Rename
                        </button>
                        <button
                          className="link danger"
                          type="button"
                          style={{ marginLeft: 14 }}
                          {...unavailable(viewing, "destructive")}
                          onClick={() => setRemoving(extension)}
                        >
                          Delete
                        </button>
                      </td>
                    </tr>
                  );
                })}
              </tbody>
            </table>
          )}
        </div>
      </div>
      {detail ? (
        <ExtensionDetail
          extension={directory.extensions.find((extension) => extension.number === detail.number) ?? detail}
          onDoNotDisturb={(on) => void setDoNotDisturb(detail, on)}
          onWithholdCallerId={(on) => void setWithholdCallerId(detail, on)}
          onRejectAnonymous={(on) => void setRejectAnonymous(detail, on)}
          onForwarding={(forwarding) => void setForwarding(detail, forwarding)}
          onOutboundCallerId={(number) => void setOutboundCallerId(detail, number)}
          onOutboundFlow={(flowId) => void setOutboundFlow(detail, flowId)}
          onRegistration={(allowed) => void setRegistration(detail, allowed)}
          credential={credentials.get(detail.number)}
          registration={registrations.get(detail.number)}
          ims={imsLines.get(detail.number)}
          teamsNumber={teamsNumbers.get(detail.number)}
          arnaconIdentity={arnaconIdentities.get(detail.number)}
          onProvision={() => void provision(detail)}
          onAddMailbox={() => void addMailbox(detail)}
          onRemoveMailbox={() => setUnmailing(detail)}
          onClose={() => setDetail(null)}
        />
      ) : null}
      {adding ? <AddExtensions onClose={() => setAdding(false)} /> : null}
      {editing ? <RenameExtension extension={editing} onClose={() => setEditing(null)} /> : null}
      {issued ? <IssuedPassword credential={issued} onClose={() => setIssued(null)} /> : null}
      {provisioned ? (
        <ProvisioningCode
          extension={provisioned.extension}
          link={provisioned.link}
          onClose={() => setProvisioned(null)}
        />
      ) : null}
      {removing ? (
        <Confirm
          title={`Delete extension ${removing.number}?`}
          message={`${removing.name} will no longer be reachable, and its phone's password stops working. A flow or queue that rings it keeps it.`}
          confirm="Delete"
          onConfirm={() => void remove(removing)}
          onClose={() => setRemoving(null)}
        />
      ) : null}
      {unmailing ? (
        <Confirm
          title={`Take extension ${unmailing.number}'s mailbox away?`}
          message="Its recorded messages will also be deleted, and a caller nobody answers hears nothing. A flow that records into this mailbox keeps it."
          confirm="Take it away"
          onConfirm={() => void removeMailbox(unmailing)}
          onClose={() => setUnmailing(null)}
        />
      ) : null}
      {rotating ? (
        <Confirm
          title={`A new password for extension ${rotating.number}?`}
          message="The phone's current password stops working at once. Enter the new one in the phone straight after."
          confirm="New password"
          onConfirm={() => void issue(rotating)}
          onClose={() => setRotating(null)}
        />
      ) : null}
      {revoking ? (
        <Confirm
          title={`Revoke extension ${revoking.number}'s password?`}
          message="Its phone can no longer register until it gets a new password."
          confirm="Revoke"
          onConfirm={() => void revoke(revoking)}
          onClose={() => setRevoking(null)}
        />
      ) : null}
    </>
  );
}

/** The SIP layer behind one extension: its identity, its password, and where its phone is registered. */
function ExtensionDetail({
  extension,
  credential,
  registration,
  ims,
  teamsNumber,
  arnaconIdentity,
  onProvision,
  onAddMailbox,
  onRemoveMailbox,
  onDoNotDisturb,
  onWithholdCallerId,
  onRejectAnonymous,
  onForwarding,
  onOutboundCallerId,
  onOutboundFlow,
  onRegistration,
  onClose,
}: {
  extension: Extension;
  /** Put it on do-not-disturb, or take it off. */
  onDoNotDisturb: (on: boolean) => void;
  onWithholdCallerId: (on: boolean) => void;
  onRejectAnonymous: (on: boolean) => void;
  /** Save where it forwards its calls. */
  onForwarding: (forwarding: CallForwarding) => void;
  /** Switch registration off or on. */
  onRegistration: (allowed: boolean) => void;
  /** Choose the number its calls out show; empty for the trunk's own. */
  onOutboundCallerId: (number: string) => void;
  /** Choose the outbound flow its calls out run; empty for the organisation's own. */
  onOutboundFlow: (flowId: string) => void;
  credential: CredentialState | undefined;
  registration: ExtensionRegistration | undefined;
  ims: ImsLineRegistrations | undefined;
  /** The Teams user's number, when the extension rings one. */
  teamsNumber?: string;
  /** The Arnacon app identity the extension is bound to, when it is. */
  arnaconIdentity?: string;
  onProvision: () => void;
  onAddMailbox: () => void;
  onRemoveMailbox: () => void;
  onClose: () => void;
}) {
  const viewing = useViewing();
  const access = useAccess();
  const organisationFlow = organisationOutbound(useFlows());
  const contacts = registration?.contacts ?? [];
  const registered = contacts.length > 0 || ims?.registered === true;
  const realm = credential?.realm;
  return (
    <Modal title={`Extension ${extension.number}`} onClose={onClose} width={560}>
      <div className="stack">
        <div className="row" style={{ gap: 12, alignItems: "center" }}>
          <span className="avatar" style={avatarTint(extension.number)}>
            {initials(extension.name)}
          </span>
          <span className="stack-tight" style={{ gap: 2 }}>
            <span style={{ fontWeight: 600 }}>{extension.name}</span>
            <span className="faint mono">{extension.number}</span>
          </span>
          <span style={{ marginLeft: "auto" }}>
            {registrationOff(extension) ? (
              <span className="pill warn">registration off</span>
            ) : registered ? (
              <span className="pill ok">registered</span>
            ) : (
              <span className="pill idle">offline</span>
            )}
          </span>
        </div>

        <CallsIn
          extension={extension}
          onDoNotDisturb={onDoNotDisturb}
          onWithholdCallerId={onWithholdCallerId}
          onRejectAnonymous={onRejectAnonymous}
          onForwarding={onForwarding}
        />

        <div className="stack-tight">
          <span className="section-title">Calls out</span>
          <dl className="review">
            <dt>Caller ID</dt>
            <dd>
              <OwnNumberSelect
                label={`Caller ID for calls from extension ${extension.number}`}
                value={extension.outbound_caller_id ?? ""}
                none="The trunk's own number"
                onChange={onOutboundCallerId}
              />
              <span className="hint">
                One of the organisation's own numbers, shown to whoever is called where a call out presents the caller.
              </span>
            </dd>
            <dt>Outbound flow</dt>
            <dd>
              <OutboundFlowSelect
                label={`Outbound flow for calls from extension ${extension.number}`}
                value={extension.outbound_flow_id ?? ""}
                organisation={organisationFlow}
                onChange={onOutboundFlow}
              />
              <OrganisationOutboundHint organisation={organisationFlow} />
              <span className="hint">
                A flow that refuses a destination, abroad for one, keeps this extension from calling it. Emergency
                numbers always go through the organisation's own.
              </span>
            </dd>
          </dl>
        </div>

        <div className="stack-tight">
          <span className="section-title">SIP identity</span>
          <dl className="review">
            <dt>Address of record</dt>
            <dd className="mono">
              {realm ? (
                `sip:${extension.number}@${realm}`
              ) : (
                <span className="faint">set a password to give it a SIP identity</span>
              )}
            </dd>
            {realm ? (
              <>
                <dt>Realm</dt>
                <dd className="mono">{realm}</dd>
              </>
            ) : null}
            <dt>Registrar</dt>
            <dd className="mono">port 5061, TLS</dd>
            <dt>Registration</dt>
            <dd>
              <Switch
                on={extension.registration_allowed}
                onChange={onRegistration}
                label={`Allow extension ${extension.number} to register`}
              />
              <span className="hint">
                Off, its phone is refused when it registers and a registered phone is dropped, so it is not rung. The
                extension still works as a destination in a flow, where it reads as unavailable, and its password is
                kept for when you switch it back on.
              </span>
            </dd>
            <dt>Phone</dt>
            <dd>
              {credential?.current ? (
                <button className="btn small" type="button" {...unavailable(viewing, "secret")} onClick={onProvision}>
                  <Icon name="qr" size={14} strokeWidth={1.6} />
                  Set up a phone
                </button>
              ) : (
                <span className="faint">set a password first</span>
              )}
            </dd>
            <dt>Password</dt>
            <dd>
              {credential ? (
                credential.current ? (
                  <span className="row" style={{ gap: 8 }}>
                    <span className="pill ok">set</span>
                    <span className="faint">{ago(credential.rotated_at)}</span>
                  </span>
                ) : (
                  <span className="pill warn">needs a new password</span>
                )
              ) : (
                <span className="faint">none</span>
              )}
            </dd>
          </dl>
        </div>

        <Devices number={extension.number} registration={registration} disabled={unavailable(viewing, "secret")} />

        <div className="stack-tight">
          <span className="section-title">Voicemail</span>
          {extension.mailbox ? (
            <span className="row" style={{ gap: 12, alignItems: "center", flexWrap: "wrap" }}>
              <span className="muted">
                It has a mailbox of its own. A flow that rings it can send the caller there without
                naming a mailbox.
              </span>
              <Link className="link" to="/voicemail">
                Messages
              </Link>
              {holds(access, "mailboxes") ? (
                <button className="link danger" type="button" onClick={onRemoveMailbox}>
                  Take it away
                </button>
              ) : (
                <span className="faint" title={missing("mailboxes")}>
                  Taking it away needs the mailboxes section.
                </span>
              )}
            </span>
          ) : (
            <span className="row" style={{ gap: 12, alignItems: "center", flexWrap: "wrap" }}>
              <span className="muted">
                It has no mailbox, so a caller nobody answers cannot leave a message.
              </span>
              <button className="btn small" type="button" onClick={onAddMailbox}>
                Give it a mailbox
              </button>
            </span>
          )}
        </div>

        {ims ? <ImsRegistration line={ims} /> : null}

        {teamsNumber ? <TeamsBinding number={teamsNumber} /> : null}

        {arnaconIdentity ? <ArnaconBinding identity={arnaconIdentity} /> : null}

        <div className="stack-tight">
          <span className="section-title">Registration</span>
          {contacts.length > 0 ? (
            <>
              {contacts.map((contact) => (
                <div key={contact.contact} className="card" style={{ padding: "10px 12px", boxShadow: "none" }}>
                  <span className="stack-tight" style={{ gap: 4 }}>
                    <span className="mono" style={{ wordBreak: "break-all" }}>
                      {contact.contact}
                    </span>
                    <span className="row faint" style={{ gap: 12, fontSize: 12.5, flexWrap: "wrap" }}>
                      <span className="mono">from {contact.source ?? "unknown"}</span>
                      <span>expires {until(contact.expires_at)}</span>
                    </span>
                  </span>
                </div>
              ))}
              {registration ? (
                <span className="faint" style={{ fontSize: 12.5 }}>
                  Last seen {ago(registration.last_seen)}.
                </span>
              ) : null}
            </>
          ) : (
            <div className="notice">
              <Icon name="warning" />
              <span>
                Its phone is not registered. It reaches this PBX at its SIP domain on port 5061 over TLS, with
                the extension number as the username and its issued password.
              </span>
            </div>
          )}
        </div>

        {/* The capture is an administrator's: no section grants it. */}
        {access.administrator ? (
          <div className="stack-tight">
            <span className="section-title">Recent SIP</span>
            <span className="hint">
              What this extension's address-of-record was named in: its registrations, the subscriptions its phone
              holds and the calls addressed to it. Every message is kept, so a registration this PBX turned down is
              here too.
            </span>
            <ExtensionTrace number={extension.number} />
          </div>
        ) : null}
      </div>
    </Modal>
  );
}

/** An extension bound to a Microsoft Teams user: it rings there and nowhere else. */
export function TeamsBinding({ number }: { number: string }) {
  return (
    <div className="stack-tight">
      <span className="section-title">Microsoft Teams</span>
      <span className="row" style={{ gap: 10, alignItems: "center", flexWrap: "wrap" }}>
        <span className="pill idle">Teams</span>
        <span className="mono">{number}</span>
      </span>
      <span className="hint">
        It rings this Teams user in Teams only: a phone registered to it is not rung. Calls the user places from
        Teams leave as this extension's. Change it on the <Link to="/teams">Microsoft Teams</Link> page.
      </span>
    </div>
  );
}

/** An extension bound to an Arnacon app identity, whose app rings beside its phones. */
export function ArnaconBinding({ identity }: { identity: string }) {
  return (
    <div className="stack-tight">
      <span className="section-title">Arnacon</span>
      <span className="row" style={{ gap: 10, alignItems: "center", flexWrap: "wrap" }}>
        <span className="pill idle">Arnacon</span>
        <span className="mono">{identity}</span>
      </span>
      <span className="hint">
        The app rings beside the extension's phones; calls from the app are not routed yet. Change it on the{" "}
        <Link to="/arnacon">Arnacon</Link> page.
      </span>
    </div>
  );
}

/** One extension's recent SIP, read from the capture. */
function ExtensionTrace({ number }: { number: string }) {
  const [exchanges, setExchanges] = useState<ExchangeSummary[] | null>(null);

  useEffect(() => {
    setExchanges(null);
    api.captures.extension(number, 24 * 7, 20).then(setExchanges, toastError);
  }, [number]);

  return (
    <SipTrace
      exchanges={exchanges}
      pcapUrl={api.captures.pcapUrl}
      empty="Nothing in the last week named this extension."
    />
  );
}

/**
 * An IMS line's devices and their IMS registration: the user's mobile and desk phone register to the IMS,
 * not to this PBX, and the S-CSCF reports each registration, refresh and de-registration.
 */
function ImsRegistration({ line }: { line: ImsLineRegistrations }) {
  return (
    <div className="stack-tight">
      <span className="section-title">IMS registration</span>
      <span className="hint">
        <span className="mono">{line.impu}</span> registers to the IMS core, which tells this PBX each time one of
        its phones registers, refreshes or leaves.
      </span>
      {line.devices.length === 0 ? (
        <span className="faint">No phone of this line has registered since the PBX was told of it.</span>
      ) : (
        line.devices.map((device) => {
          const access = accessLabel(device.access);
          return (
            <div key={device.device} className="card" style={{ padding: "10px 12px", boxShadow: "none" }}>
              <span className="stack-tight" style={{ gap: 4 }}>
                <span className="row" style={{ gap: 8, alignItems: "center" }}>
                  <span style={{ fontWeight: 500 }}>{deviceLabel(device)}</span>
                  {device.state === "registered" ? (
                    <span className="pill ok">registered</span>
                  ) : device.state === "expired" ? (
                    <span className="pill warn">expired</span>
                  ) : (
                    <span className="pill idle">deregistered</span>
                  )}
                  {access ? (
                    <span className="faint" title={device.access ?? undefined}>
                      {access}
                    </span>
                  ) : null}
                </span>
                <span className="mono faint" style={{ wordBreak: "break-all", fontSize: 12.5 }}>
                  {device.device}
                </span>
                <span className="row faint" style={{ gap: 12, fontSize: 12.5, flexWrap: "wrap" }}>
                  {device.state === "registered" ? (
                    <span>expires {until(device.expires_at)}</span>
                  ) : (
                    <span>since {ago(device.expires_at)}</span>
                  )}
                  <span>last told {ago(device.updated_at)}</span>
                </span>
              </span>
            </div>
          );
        })
      )}
    </div>
  );
}

function RegistrationCell({
  extension,
  registration,
  ims,
}: {
  extension: Extension;
  registration: ExtensionRegistration | undefined;
  ims: ImsLineRegistrations | undefined;
}) {
  const off = registrationOff(extension);
  if (off) {
    return (
      <span className="pill warn" title={off.title}>
        {off.text}
      </span>
    );
  }
  if (ims && (!registration || registration.contacts.length === 0)) {
    const devices = registeredDevices(ims);
    if (devices.length === 0) return <span className="faint">offline</span>;
    return (
      <span className="pill ok" title={`Registered to the IMS: ${devices.join(", ")}`}>
        {devices.join(" + ").toLowerCase()}
      </span>
    );
  }
  if (!registration || registration.contacts.length === 0) {
    return <span className="faint">offline</span>;
  }
  const { contacts } = registration;
  const where = contacts.map((contact) => contact.source ?? contact.contact).join("\n");
  return (
    <span className="pill ok" title={where}>
      registered{contacts.length > 1 ? ` ×${contacts.length}` : ""}
    </span>
  );
}

function CredentialCell({ credential }: { credential: CredentialState | undefined }) {
  if (!credential) return <span className="faint">no password</span>;
  if (!credential.current) {
    return (
      <span className="pill warn" title={`Made for ${credential.realm}, which is no longer this organisation's SIP domain`}>
        needs a new password
      </span>
    );
  }
  return (
    <span className="row" style={{ gap: 8 }}>
      <span className="pill ok">password set</span>
      <span className="faint">{ago(credential.rotated_at)}</span>
    </span>
  );
}

/** A password just issued, with what a phone is configured with. This is the only time it is shown. */
/**
 * A provisioning link, shown once: the QR code a phone's camera reads, and the same URL to send.
 * Both are the credential, which is why this says so and why it does not last.
 */
function ProvisioningCode({
  extension,
  link,
  onClose,
}: {
  extension: Extension;
  link: IssuedProvisioningLink;
  onClose: () => void;
}) {
  // The same encoder the two-step enrolment code is drawn with: the server sends the URL, not a
  // picture of it. Only a URL longer than the largest QR code holds is refused, and then the link
  // itself is still there to copy.
  const code = useMemo(() => {
    try {
      return encodeQr(link.url);
    } catch (failure) {
      if (failure instanceof RangeError) return null;
      throw failure;
    }
  }, [link.url]);
  const canCopy = window.isSecureContext && typeof navigator.clipboard?.writeText === "function";
  const copy = async () => {
    try {
      await navigator.clipboard.writeText(link.url);
      toast("Provisioning link copied");
    } catch (error) {
      toastError(error);
    }
  };
  return (
    <Modal title={`Set up a phone for ${extension.number}`} onClose={onClose} width={520}>
      <div className="stack">
        <div className="scan">
          {code ? <QrCodeImage code={code} label={`Provisioning code for extension ${extension.number}`} /> : null}
          <div className="stack-tight">
            <span>{code ? "Scan this in Linphone, under remote provisioning." : "Open this link in Linphone."}</span>
            <span className="hint">
              It sets the phone up as {extension.name}, and expires {until(link.expires_at)}. On the phone
              itself, <a href={link.linphone_url}>open it in Linphone</a> instead of scanning.
            </span>
          </div>
        </div>
        <div className="notice info">
          <Icon name="lock" />
          <span>
            The link works once, and anyone who opens it can register as this extension. Send it the way you
            would send the password, and issue a new one rather than reusing this.
          </span>
        </div>
        <dl className="review">
          <dt>Link</dt>
          <dd>
            <span className="row">
              <input
                className="input mono"
                readOnly
                value={link.url}
                onFocus={(event) => event.currentTarget.select()}
                aria-label="Provisioning link"
              />
              {canCopy ? (
                <button className="btn small" type="button" onClick={() => void copy()}>
                  Copy
                </button>
              ) : null}
            </span>
          </dd>
        </dl>
        <div className="panel-foot" style={{ marginTop: 4 }}>
          <button className="btn primary" type="button" onClick={onClose}>
            Done
          </button>
        </div>
      </div>
    </Modal>
  );
}

function IssuedPassword({ credential, onClose }: { credential: IssuedCredential; onClose: () => void }) {
  const canCopy = window.isSecureContext && typeof navigator.clipboard?.writeText === "function";
  const copy = async () => {
    try {
      await navigator.clipboard.writeText(credential.password);
      toast("Password copied");
    } catch (error) {
      toastError(error);
    }
  };
  return (
    <Modal title={`Extension ${credential.username}`} onClose={onClose} width={500}>
      <div className="stack">
        <div className="notice info">
          <Icon name="lock" />
          <span>Enter this in the phone now. The password is shown only here; if it is lost, set a new one.</span>
        </div>
        <dl className="review">
          <dt>Username</dt>
          <dd className="mono">{credential.username}</dd>
          <dt>Password</dt>
          <dd>
            <span className="row">
              <input className="input mono" readOnly value={credential.password} onFocus={(event) => event.currentTarget.select()} aria-label="Password" />
              {canCopy ? (
                <button className="btn small" type="button" onClick={() => void copy()}>
                  Copy
                </button>
              ) : null}
            </span>
          </dd>
          <dt>SIP domain</dt>
          <dd className="mono">{credential.realm}</dd>
          <dt>Registrar</dt>
          <dd className="mono">{credential.realm}, port 5061, TLS</dd>
        </dl>
        <div className="panel-foot" style={{ marginTop: 4 }}>
          <button className="btn primary" type="button" onClick={onClose}>
            Done
          </button>
        </div>
      </div>
    </Modal>
  );
}

function AddExtensions({ onClose }: { onClose: () => void }) {
  const [first, setFirst] = useState("");
  const [count, setCount] = useState(1);
  const [names, setNames] = useState("");
  const [voicemail, setVoicemail] = useState(true);
  const [busy, setBusy] = useState(false);

  const numbers = /^[1-9][0-9]{1,5}$/.test(first)
    ? Array.from({ length: Math.max(1, Math.min(count, 200)) }, (_, index) => String(Number(first) + index)).filter(
        (number) => number.length === first.length,
      )
    : [];
  const nameList = names.split("\n").map((name) => name.trim());

  const submit = async (event: FormEvent) => {
    event.preventDefault();
    setBusy(true);
    let created = 0;
    try {
      for (const [index, number] of numbers.entries()) {
        await api.extensions.create({ number, name: nameList[index] || `Extension ${number}`, voicemail });
        created += 1;
      }
      toast(created === 1 ? `Extension ${numbers[0]} added` : `${created} extensions added`);
      onClose();
    } catch (error) {
      toastError(error);
    } finally {
      await refresh("extensions");
      setBusy(false);
    }
  };

  return (
    <Modal title="Add extensions" onClose={onClose}>
      <form className="stack" onSubmit={submit}>
        <div className="grid-2">
          <Field label="First number">
            <input className="input mono" value={first} onChange={(event) => setFirst(event.target.value.replace(/\D/g, ""))} autoFocus placeholder="201" />
          </Field>
          <Field label="How many" hint={numbers.length > 1 ? `${numbers[0]}–${numbers[numbers.length - 1]}` : undefined}>
            <input
              className="input mono"
              type="number"
              min={1}
              max={200}
              value={count}
              onChange={(event) => setCount(Math.max(1, Math.min(200, Number(event.target.value) || 1)))}
            />
          </Field>
        </div>
        <Field label={<>Names <span className="faint">optional, one per line</span></>}>
          <textarea className="textarea" rows={3} value={names} onChange={(event) => setNames(event.target.value)} />
        </Field>
        <SwitchRow
          label="A mailbox each"
          hint="A flow can then send a caller nobody answers to that extension's own mailbox. A door phone or a lift needs none."
          on={voicemail}
          onChange={setVoicemail}
        />
        <div className="panel-foot" style={{ marginTop: 4 }}>
          <button className="btn" type="button" onClick={onClose}>
            Cancel
          </button>
          <button className="btn primary" type="submit" disabled={busy || numbers.length === 0}>
            {numbers.length > 1 ? `Add ${numbers.length} extensions` : "Add extension"}
          </button>
        </div>
      </form>
    </Modal>
  );
}

function RenameExtension({ extension, onClose }: { extension: Extension; onClose: () => void }) {
  const [name, setName] = useState(extension.name);
  const [busy, setBusy] = useState(false);
  const submit = async (event: FormEvent) => {
    event.preventDefault();
    setBusy(true);
    try {
      await api.extensions.rename(extension.number, name);
      await refresh("extensions");
      onClose();
    } catch (error) {
      toastError(error);
      setBusy(false);
    }
  };
  return (
    <Modal title={`Extension ${extension.number}`} onClose={onClose}>
      <form className="stack" onSubmit={submit}>
        <Field label="Name" hint="The number itself cannot change; flows and queues name extensions by number.">
          <input className="input" value={name} onChange={(event) => setName(event.target.value)} autoFocus />
        </Field>
        <div className="panel-foot" style={{ marginTop: 4 }}>
          <button className="btn" type="button" onClick={onClose}>
            Cancel
          </button>
          <button className="btn primary" type="submit" disabled={busy || !name.trim()}>
            Save
          </button>
        </div>
      </form>
    </Modal>
  );
}
