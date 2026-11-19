// The organisation's permission groups: which sections of the console a member may manage, and who is in
// each group. An administrator's card on the Users page; the API refuses it to anybody else.

import { type FormEvent, useState } from "react";
import { api } from "../api/client";
import type { OrganisationUser, PermissionGroup, Section } from "../api/types";
import { groupProblem, sameSet, sectionChoices, sectionsSummary, withSection } from "../permissionGroups";
import { Field } from "./Fields";
import { Icon } from "./Icon";
import { personLabel } from "../identityLink";
import { Confirm, Modal } from "./Modal";
import { toast, toastError } from "./Toasts";

export function PermissionGroups({
  groups,
  offered,
  users,
  onChanged,
}: {
  groups: PermissionGroup[] | null;
  /** The sections the server offers. */
  offered: Section[];
  users: OrganisationUser[];
  /** Told when a group was made, changed or deleted, so the page reads them again. */
  onChanged: () => void;
}) {
  const [editing, setEditing] = useState<PermissionGroup | "new" | null>(null);
  const [removing, setRemoving] = useState<PermissionGroup | null>(null);
  const names = new Map(users.map((user) => [user.id, personLabel(user)]));

  const remove = async (group: PermissionGroup) => {
    try {
      await api.permissionGroups.remove(group.id);
      toast(`“${group.name}” deleted`);
    } catch (error) {
      toastError(error);
    }
    onChanged();
  };

  return (
    <div className="card table-card">
      <div className="panel-head" style={{ padding: "14px 16px 0" }}>
        <h2>Permission groups</h2>
        <button className="btn small" type="button" onClick={() => setEditing("new")}>
          <Icon name="plus" size={13} strokeWidth={1.8} />
          New group
        </button>
      </div>
      <p className="faint" style={{ fontSize: 12.5, margin: "6px 16px 10px" }}>
        A member holds every section of every group they are in, on top of their own extensions, voicemail and calls.
        Administrators hold them all. Users, invitations, roles, groups, API tokens and access rules can never be granted.
      </p>
      {groups === null ? (
        <div className="loading">Loading…</div>
      ) : groups.length === 0 ? (
        <p className="faint" style={{ margin: "0 16px 16px" }}>
          No groups yet. A member has only their own voicemail and calls until they are in one.
        </p>
      ) : (
        <table className="table">
          <thead>
            <tr>
              <th>Group</th>
              <th>Sections</th>
              <th style={{ width: 200 }}>Members</th>
              <th style={{ width: 130 }} />
            </tr>
          </thead>
          <tbody>
            {groups.map((group) => (
              <tr key={group.id}>
                <td style={{ fontWeight: 500 }}>{group.name}</td>
                <td className="muted">{sectionsSummary(group.sections)}</td>
                <td className="muted">
                  {group.members.length ? group.members.map((id) => names.get(id) ?? "someone removed").join(", ") : <span className="faint">nobody</span>}
                </td>
                <td className="actions">
                  <button className="link" type="button" onClick={() => setEditing(group)}>
                    Edit
                  </button>
                  <button className="link danger" style={{ marginLeft: 14 }} type="button" onClick={() => setRemoving(group)}>
                    Delete
                  </button>
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      )}
      {editing ? (
        <GroupForm
          group={editing === "new" ? null : editing}
          offered={offered}
          users={users}
          onClose={() => setEditing(null)}
          onSaved={() => {
            setEditing(null);
            onChanged();
          }}
        />
      ) : null}
      {removing ? (
        <Confirm
          title={`Delete “${removing.name}”?`}
          message="Its members lose the sections only this group gave them, on their next request. Nobody is removed."
          confirm="Delete"
          onConfirm={() => void remove(removing)}
          onClose={() => setRemoving(null)}
        />
      ) : null}
    </div>
  );
}

/** A group's name, the sections it grants, and the members who hold them. */
export function GroupForm({
  group,
  offered,
  users,
  onClose,
  onSaved,
}: {
  group: PermissionGroup | null;
  offered: Section[];
  users: OrganisationUser[];
  onClose: () => void;
  onSaved: () => void;
}) {
  const [name, setName] = useState(group?.name ?? "");
  const [sections, setSections] = useState<Section[]>(group?.sections ?? []);
  const [members, setMembers] = useState<string[]>(group?.members ?? []);
  const [busy, setBusy] = useState(false);
  // Every person is listed, so an administrator looking for where groups apply finds them; an administrator's
  // box is disabled because they hold every section already and a group takes effect once their role is member.
  const candidates = users;
  const problem = groupProblem(name);

  const submit = async (event: FormEvent) => {
    event.preventDefault();
    if (problem) return;
    setBusy(true);
    try {
      const settings = { name: name.trim(), sections };
      const saved = group ? await api.permissionGroups.update(group.id, settings) : await api.permissionGroups.create(settings);
      if (!sameSet(saved.members, members)) await api.permissionGroups.setMembers(saved.id, members);
      toast(group ? `“${settings.name}” saved` : `“${settings.name}” created`);
      onSaved();
    } catch (error) {
      toastError(error);
      setBusy(false);
    }
  };

  return (
    <Modal title={group ? `Group “${group.name}”` : "New permission group"} onClose={onClose} width={560}>
      <form className="stack" onSubmit={submit}>
        <Field label="Name" hint="For example Reception or Telephony admins.">
          <input className="input" value={name} onChange={(event) => setName(event.target.value)} autoFocus />
        </Field>
        <Field label="Sections" hint="What a member of this group may manage, beyond their own voicemail and calls.">
          <div className="stack-tight">
            {sectionChoices(offered).map((choice) => (
              <label key={choice.name} className="row" style={{ gap: 8, alignItems: "flex-start" }}>
                <input
                  type="checkbox"
                  style={{ marginTop: 3 }}
                  checked={sections.includes(choice.name)}
                  onChange={(event) => setSections(withSection(sections, offered, choice.name, event.target.checked))}
                />
                <span>
                  <span style={{ fontWeight: 500 }}>{choice.label}</span>
                  {choice.description ? <span className="faint" style={{ display: "block", fontSize: 12.5 }}>{choice.description}</span> : null}
                </span>
              </label>
            ))}
          </div>
        </Field>
        <Field label="Members" hint="Groups apply to members. Administrators already hold every section.">
          {candidates.length === 0 ? (
            <span className="hint">The organisation has no members yet.</span>
          ) : (
            <div className="stack-tight">
              {candidates.map((user) => (
                <label key={user.id} className="row" style={{ gap: 8 }}>
                  <input
                    type="checkbox"
                    checked={members.includes(user.id)}
                    disabled={user.role === "admin"}
                    onChange={(event) =>
                      setMembers(event.target.checked ? [...members.filter((member) => member !== user.id), user.id] : members.filter((member) => member !== user.id))
                    }
                  />
                  <span>{user.name}</span>
                  <span className="faint">{user.email}</span>
                  {user.role === "admin" ? (
                    <span className="faint">Administrator: holds every section. Groups take effect when the role is member.</span>
                  ) : null}
                </label>
              ))}
            </div>
          )}
        </Field>
        <div className="panel-foot" style={{ marginTop: 4 }}>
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
