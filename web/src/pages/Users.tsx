// The organisation's people: who can sign in, whether each is an administrator or a member, which
// extensions each holds, and the one-time links that add somebody. An administrator's page.

import { type FormEvent, useCallback, useEffect, useState } from "react";
import { api } from "../api/client";
import type { Me, OrganisationUser, People, PermissionGroup, Role, Section, UserInvitation } from "../api/types";
import { Field } from "../components/Fields";
import { Icon } from "../components/Icon";
import { SpokenLanguageModal } from "../components/SpokenLanguage";
import { PermissionGroups } from "../components/PermissionGroups";
import { Confirm, Modal } from "../components/Modal";
import { Topbar } from "../components/Page";
import { toast, toastError } from "../components/Toasts";
import { avatarTint, day, initials } from "../format";
import { inviteNotice } from "../invites";
import { nameProblem } from "../identityLink";
import { groupsOf } from "../permissionGroups";
import { factorSummary } from "../secondFactorStanding";
import { unavailable, useViewing } from "../view";

const EMAIL = /^[^@\s]+@[^@\s]+$/;

const ROLE_NAMES: Record<Role, string> = { admin: "Administrator", member: "Member" };

/** What the identity provider owns of a person, said under their name, so an administrator knows why a hand
 *  edit of it is undone by the next sign-in. A group or the role set by hand is none of it: a sign-in never
 *  changes those. */
export function providerNotes(user: OrganisationUser): string[] {
  const notes: string[] = [];
  if (user.identity_provider) notes.push("Signs in through your identity provider");
  if (user.admin_from_identity_provider) notes.push("Administrator from your identity provider: the next sign-in takes it back if the provider stops saying so");
  if (user.identity_provider_groups.length > 0) {
    notes.push(`Groups from your identity provider: ${user.identity_provider_groups.join(", ")}. The next sign-in sets them again`);
  }
  return notes;
}

export function Users({ me }: { me: Me }) {
  const viewing = useViewing();
  const [people, setPeople] = useState<People | null>(null);
  const [inviting, setInviting] = useState(false);
  const [removing, setRemoving] = useState<OrganisationUser | null>(null);
  const [renaming, setRenaming] = useState<OrganisationUser | null>(null);
  const [speaking, setSpeaking] = useState<OrganisationUser | null>(null);
  const [unlinking, setUnlinking] = useState<OrganisationUser | null>(null);

  const [groups, setGroups] = useState<PermissionGroup[] | null>(null);
  const [offered, setOffered] = useState<Section[]>([]);

  const load = useCallback(() => {
    api.users.list().then(setPeople, toastError);
    api.permissionGroups.list().then(setGroups, toastError);
  }, []);
  useEffect(load, [load]);
  // The sections on offer are the server's, read once: a group's form lists exactly these.
  useEffect(() => {
    api.permissionGroups.sections().then(setOffered, toastError);
  }, []);

  const setRole = async (user: OrganisationUser, role: Role) => {
    try {
      await api.users.setRole(user.id, role);
      toast(`${user.name} is now ${role === "admin" ? "an administrator" : "a member"}`);
    } catch (error) {
      toastError(error);
    }
    load();
  };

  const remove = async (user: OrganisationUser) => {
    try {
      await api.users.remove(user.id);
      toast(`${user.name} removed`);
    } catch (error) {
      toastError(error);
    }
    load();
  };

  const unlink = async (user: OrganisationUser) => {
    try {
      await api.users.unlinkIdentityProvider(user.id);
      toast(`${user.name} is no longer linked to the identity provider`);
    } catch (error) {
      toastError(error);
    }
    load();
  };

  const withdraw = async (id: string, email: string) => {
    try {
      await api.users.withdrawInvite(id);
      toast(`The invite for ${email} no longer works`);
    } catch (error) {
      toastError(error);
    }
    load();
  };

  const administrators = people?.users.filter((user) => user.role === "admin").length ?? 0;

  return (
    <>
      <Topbar
        title="Users"
        note={people ? `${people.users.length} in ${me.organisation.name}` : undefined}
        actions={
          <button className="btn primary" type="button" {...unavailable(viewing, "secret")} onClick={() => setInviting(true)}>
            <Icon name="plus" size={14} strokeWidth={1.8} />
            Invite someone
          </button>
        }
      />
      <div className="page stack">
        <div className="card table-card">
          {!people ? (
            <div className="loading">Loading…</div>
          ) : (
            <table className="table">
              <thead>
                <tr>
                  <th>Person</th>
                  <th style={{ width: 170 }}>Role</th>
                  <th style={{ width: 180 }}>Extensions</th>
                  <th style={{ width: 200 }}>Groups</th>
                  <th style={{ width: 170 }}>Two-step sign-in</th>
                  <th style={{ width: 120 }}>Since</th>
                  <th style={{ width: 100 }} />
                </tr>
              </thead>
              <tbody>
                {people.users.map((user) => {
                  const yourself = user.id === me.user?.user_id;
                  // The last administrator stays one: the API refuses it too, this says why before anybody tries.
                  const lastAdministrator = user.role === "admin" && administrators === 1;
                  return (
                    <tr key={user.id}>
                      <td>
                        <span className="row" style={{ gap: 10 }}>
                          <span className="avatar" style={avatarTint(user.email)}>
                            {initials(user.name)}
                          </span>
                          <span>
                            <span style={{ fontWeight: 500, display: "block" }}>{user.name}</span>
                            <span className="mono faint" style={{ fontSize: 12 }}>
                              {user.email}
                            </span>
                            {user.spoken_language ? (
                              <span className="faint" style={{ fontSize: 12, display: "block" }}>
                                Speaks <span className="mono">{user.spoken_language}</span>
                              </span>
                            ) : null}
                            {providerNotes(user).map((note) => (
                              <span key={note} className="faint" style={{ fontSize: 12, display: "block" }}>
                                {note}
                              </span>
                            ))}
                          </span>
                        </span>
                      </td>
                      <td>
                        <select
                          className="select"
                          aria-label={`${user.name}'s role`}
                          value={user.role}
                          disabled={lastAdministrator}
                          title={lastAdministrator ? "The organisation's only administrator stays one. Make somebody else one first." : undefined}
                          onChange={(event) => void setRole(user, event.target.value as Role)}
                        >
                          <option value="admin">{ROLE_NAMES.admin}</option>
                          <option value="member">{ROLE_NAMES.member}</option>
                        </select>
                      </td>
                      <td className="mono muted">
                        {user.extensions.length ? user.extensions.join(", ") : <span className="faint">none</span>}
                      </td>
                      <td className="muted">
                        {user.role === "admin" ? (
                          <span className="faint">
                            every section; groups apply when the role is member
                          </span>
                        ) : groups === null ? (
                          <span className="faint">…</span>
                        ) : groupsOf(groups, user.id).length ? (
                          groupsOf(groups, user.id)
                            .map((group) => group.name)
                            .join(", ")
                        ) : (
                          <span className="faint">none</span>
                        )}
                      </td>
                      <td>
                        <span className={`pill ${factorSummary(user).tone}`}>{factorSummary(user).label}</span>
                      </td>
                      <td className="mono muted">{day(user.created_at)}</td>
                      <td className="actions">
                        <button className="link" type="button" onClick={() => setRenaming(user)}>
                          Rename
                        </button>
                        <button className="link" type="button" onClick={() => setSpeaking(user)}>
                          Language
                        </button>
                        {user.identity_provider ? (
                          <button className="link" type="button" onClick={() => setUnlinking(user)}>
                            Unlink provider
                          </button>
                        ) : null}
                        {yourself ? (
                          <span className="pill idle">You</span>
                        ) : (
                          <button
                            className="link danger"
                            type="button"
                            disabled={lastAdministrator}
                            {...unavailable(viewing, "destructive")}
                            onClick={() => setRemoving(user)}
                          >
                            Remove
                          </button>
                        )}
                      </td>
                    </tr>
                  );
                })}
              </tbody>
            </table>
          )}
        </div>
        {people && people.invites.length > 0 ? (
          <div className="card table-card">
            <table className="table">
              <thead>
                <tr>
                  <th>Invited</th>
                  <th style={{ width: 170 }}>As</th>
                  <th style={{ width: 180 }}>By</th>
                  <th style={{ width: 120 }}>Until</th>
                  <th style={{ width: 100 }} />
                </tr>
              </thead>
              <tbody>
                {people.invites.map((invite) => (
                  <tr key={invite.id}>
                    <td className="mono">{invite.email}</td>
                    <td className="muted">{ROLE_NAMES[invite.role]}</td>
                    <td className="muted">{invite.invited_by ?? <span className="faint">nobody here now</span>}</td>
                    <td className="mono muted">{day(invite.expires_at)}</td>
                    <td className="actions">
                      <button
                        className="link danger"
                        type="button"
                        {...unavailable(viewing, "secret")}
                        onClick={() => void withdraw(invite.id, invite.email)}
                      >
                        Withdraw
                      </button>
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        ) : null}
        <PermissionGroups groups={groups} offered={offered} users={people?.users ?? []} onChanged={load} />
        <p className="faint" style={{ fontSize: 12.5, margin: 0 }}>
          An administrator sets the organisation up. A member signs in to hear the voicemail of the extensions they
          hold and see their own calls; give them an extension on the Extensions page, and a permission group to let
          them manage more.
        </p>
      </div>
      {inviting ? (
        <InviteUser
          onClose={() => {
            setInviting(false);
            load();
          }}
        />
      ) : null}
      {renaming ? (
        <RenameUser
          user={renaming}
          onClose={() => {
            setRenaming(null);
            load();
          }}
        />
      ) : null}
      {speaking ? (
        <SpokenLanguageModal
          title={`Spoken language of ${speaking.name}`}
          current={speaking.spoken_language}
          save={(tag) => api.users.setSpokenLanguage(speaking.id, tag)}
          onClose={() => {
            setSpeaking(null);
            load();
          }}
        />
      ) : null}
      {unlinking ? (
        <Confirm
          title={`Unlink ${unlinking.name} from the identity provider?`}
          message={`${unlinking.email} no longer signs in through the provider until somebody links it again. The server refuses this when it would leave them no way to sign in.`}
          confirm="Unlink"
          onConfirm={() => void unlink(unlinking)}
          onClose={() => setUnlinking(null)}
        />
      ) : null}
      {removing ? (
        <Confirm
          title={`Remove ${removing.name}?`}
          message={`${removing.email} is signed out everywhere at once and can no longer sign in here.${
            removing.extensions.length
              ? ` ${removing.extensions.length === 1 ? "Extension" : "Extensions"} ${removing.extensions.join(", ")} stay${removing.extensions.length === 1 ? "s" : ""}, with ${removing.extensions.length === 1 ? "its" : "their"} phone and mailbox, held by nobody.`
              : ""
          }`}
          confirm="Remove"
          onConfirm={() => void remove(removing)}
          onClose={() => setRemoving(null)}
        />
      ) : null}
    </>
  );
}

function RenameUser({ user, onClose }: { user: OrganisationUser; onClose: () => void }) {
  const [name, setName] = useState(user.name);
  const [busy, setBusy] = useState(false);
  const problem = nameProblem(name);
  const submit = async (event: FormEvent) => {
    event.preventDefault();
    if (problem) return;
    setBusy(true);
    try {
      await api.users.rename(user.id, name.trim());
      toast("Name changed");
      onClose();
    } catch (error) {
      toastError(error);
      setBusy(false);
    }
  };
  return (
    <Modal title={`Rename ${user.name}`} onClose={onClose}>
      <form className="stack" onSubmit={submit}>
        <Field label="Name" hint={`Shown in pickers beside ${user.email}.`}>
          <input className="input" value={name} onChange={(event) => setName(event.target.value)} autoFocus />
        </Field>
        <div className="panel-foot">
          <span className="faint" style={{ marginRight: "auto", fontSize: 12.5 }}>
            {problem ?? ""}
          </span>
          <button className="btn" type="button" onClick={onClose}>
            Cancel
          </button>
          <button className="btn primary" type="submit" disabled={busy || problem !== null}>
            Save
          </button>
        </div>
      </form>
    </Modal>
  );
}

function InviteUser({ onClose }: { onClose: () => void }) {
  const [email, setEmail] = useState("");
  const [role, setRole] = useState<Role>("member");
  const [invitation, setInvitation] = useState<UserInvitation | null>(null);
  const [busy, setBusy] = useState(false);
  const canCopy = window.isSecureContext && typeof navigator.clipboard?.writeText === "function";

  const submit = async (event: FormEvent) => {
    event.preventDefault();
    setBusy(true);
    try {
      setInvitation(await api.users.invite(email.trim(), role));
    } catch (error) {
      toastError(error);
    } finally {
      setBusy(false);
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

  const notice = invitation ? inviteNotice(invitation, day(invitation.expires_at)) : null;

  return (
    <Modal title="Invite someone" onClose={onClose}>
      {invitation && notice ? (
        <div className="stack">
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
          <div className="panel-foot">
            <button className="btn primary" type="button" onClick={onClose}>
              Done
            </button>
          </div>
        </div>
      ) : (
        <form className="stack" onSubmit={submit}>
          <p className="muted" style={{ margin: 0 }}>
            The link opens this organisation's address, where they choose their name and password. It works once and
            expires after a week. It is emailed to them when a mail server is set up, and shown here once either way.
            Inviting the same address again makes an earlier link stop working and sends a new one.
          </p>
          <Field label="E-mail address" hint="They sign in with this.">
            <input className="input" type="email" placeholder="name@example.com" value={email} onChange={(event) => setEmail(event.target.value)} autoFocus />
          </Field>
          <Field
            label="Role"
            hint={
              role === "admin"
                ? "Sets the organisation up: phones, numbers, call flows, and its people."
                : "Hears the voicemail of the extensions they hold, and nothing else."
            }
          >
            <select className="select" value={role} onChange={(event) => setRole(event.target.value as Role)}>
              <option value="member">{ROLE_NAMES.member}</option>
              <option value="admin">{ROLE_NAMES.admin}</option>
            </select>
          </Field>
          <div className="panel-foot" style={{ marginTop: 4 }}>
            <button className="btn" type="button" onClick={onClose}>
              Cancel
            </button>
            <button className="btn primary" type="submit" disabled={busy || !EMAIL.test(email.trim())}>
              Invite
            </button>
          </div>
        </form>
      )}
    </Modal>
  );
}
