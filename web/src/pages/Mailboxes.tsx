import { type FormEvent, type ReactNode, useEffect, useState } from "react";
import { api } from "../api/client";
import type { EmailDelivery, Extension, Mailbox, OrganisationMail, OrganisationUser, VoicemailMessage } from "../api/types";
import { Field } from "../components/Fields";
import { Icon } from "../components/Icon";
import { Confirm, Modal } from "../components/Modal";
import { Empty, Topbar } from "../components/Page";
import { toast, toastError } from "../components/Toasts";
import { refresh, useDirectory } from "../directory";
import { duration } from "../format";
import { expiryNote } from "../retention";
import { holds, useAccess } from "../sections";
import { unavailable, useViewing, whyUnavailable } from "../view";

const DEFAULT_MAX_SECS = 180;

export function Mailboxes() {
  const directory = useDirectory();
  const viewing = useViewing();
  const [editing, setEditing] = useState<Mailbox | "new" | null>(null);
  const [removing, setRemoving] = useState<Mailbox | null>(null);
  const [opened, setOpened] = useState<Mailbox | null>(null);

  const remove = async (mailbox: Mailbox) => {
    try {
      await api.mailboxes.remove(mailbox.id);
      await refresh("mailboxes");
      toast(`“${mailbox.name}” deleted`);
    } catch (error) {
      toastError(error);
    }
  };

  return (
    <>
      <Topbar
        title="Voicemail"
        note={directory.loaded ? `${directory.mailboxes.length} mailboxes` : undefined}
        actions={
          <button className="btn primary" type="button" onClick={() => setEditing("new")}>
            <Icon name="plus" size={14} strokeWidth={1.8} />
            New mailbox
          </button>
        }
      />
      <div className="page stack">
        <div className="card table-card">
          {!directory.loaded ? (
            <div className="loading">Loading…</div>
          ) : directory.mailboxes.length === 0 ? (
            <Empty title="No mailboxes yet">
              <span>
                Every extension has a mailbox of its own; one made here is for a team to share, with its own
                greeting and length limit.
              </span>
            </Empty>
          ) : (
            <table className="table">
              <thead>
                <tr>
                  <th>Mailbox</th>
                  <th style={{ width: 150 }}>Belongs to</th>
                  <th style={{ width: 220 }}>Greeting</th>
                  <th style={{ width: 160 }}>Longest message</th>
                  <th />
                </tr>
              </thead>
              <tbody>
                {directory.mailboxes.map((mailbox) => {
                  const greeting = directory.prompts.find((prompt) => prompt.id === mailbox.greeting);
                  return (
                    <tr key={mailbox.id}>
                      <td style={{ fontWeight: 500 }}><button className="link" type="button" onClick={() => setOpened(mailbox)}>{mailbox.name}</button></td>
                      <td className="muted">
                        {mailbox.extension ? (
                          <span className="mono">{mailbox.extension}</span>
                        ) : (
                          <span className="faint">
                            shared
                            {mailbox.members.length > 0
                              ? ` · ${mailbox.members.length} ${mailbox.members.length === 1 ? "member" : "members"}`
                              : ""}
                          </span>
                        )}
                      </td>
                      <td className="muted">{greeting ? greeting.name : <span className="faint">Beep only</span>}</td>
                      <td className="mono muted">
                        {duration((mailbox.max_message_secs ?? DEFAULT_MAX_SECS) * 1000)}
                        {mailbox.max_message_secs === null ? <span className="faint"> · default</span> : null}
                      </td>
                      <td className="actions">
                        <button className="link" type="button" onClick={() => setEditing(mailbox)}>
                          Edit
                        </button>
                        <button
                          className="link danger"
                          style={{ marginLeft: 14 }}
                          type="button"
                          {...unavailable(viewing, "destructive")}
                          onClick={() => setRemoving(mailbox)}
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
      {editing ? <MailboxForm mailbox={editing === "new" ? undefined : editing} onClose={() => setEditing(null)} /> : null}
      {opened ? <Inbox key={opened.id} mailbox={opened} onClose={() => setOpened(null)} /> : null}
      {removing ? (
        <Confirm
          title={`Delete “${removing.name}”?`}
          message={
            removing.extension
              ? `Its recorded messages will also be deleted, and extension ${removing.extension} stops taking messages until it is given a mailbox again. A mailbox used by a flow cannot be deleted.`
              : "Its recorded messages will also be deleted. A mailbox used by a flow cannot be deleted."
          }
          confirm="Delete"
          onConfirm={() => void remove(removing)}
          onClose={() => setRemoving(null)}
        />
      ) : null}
    </>
  );
}

/** The voicemail of a member: the mailboxes of the extensions they hold, each with its messages open. The
 *  list comes from the API, which filters it for them; the directory is an administrator's and is not
 *  loaded for a member. */
export function MemberVoicemail() {
  const [mailboxes, setMailboxes] = useState<Mailbox[] | null>(null);
  useEffect(() => {
    let active = true;
    api.mailboxes.list().then((list) => {
      if (active) setMailboxes(list);
    }, toastError);
    return () => {
      active = false;
    };
  }, []);

  return (
    <>
      <Topbar title="Voicemail" note={mailboxes ? `${mailboxes.length} ${mailboxes.length === 1 ? "mailbox" : "mailboxes"}` : undefined} />
      <div className="page stack">
        {mailboxes === null ? (
          <div className="card">
            <div className="loading">Loading…</div>
          </div>
        ) : mailboxes.length === 0 ? (
          <div className="card">
            <Empty title="No voicemail for you yet">
              <span>
                You hear the messages left for the extensions you hold, and in the mailboxes a team shares with you. Ask
                an administrator to give you yours.
              </span>
            </Empty>
          </div>
        ) : (
          mailboxes.map((mailbox) => (
            <section className="stack" key={mailbox.id}>
              <h2 style={{ fontSize: 15, margin: 0 }}>
                {mailbox.name}
                {mailbox.extension ? <span className="mono faint"> · {mailbox.extension}</span> : null}
              </h2>
              <Messages mailbox={mailbox} />
            </section>
          ))
        )}
      </div>
    </>
  );
}

function Inbox({ mailbox, onClose }: { mailbox: Mailbox; onClose: () => void }) {
  return (
    <Modal title={mailbox.name} onClose={onClose}>
      <Messages mailbox={mailbox} />
    </Modal>
  );
}

/** A mailbox's messages, newest first, each with a player and a way to delete it. Polled, since a message
 *  arrives without anybody here doing anything. */
function Messages({ mailbox }: { mailbox: Mailbox }) {
  const viewing = useViewing();
  const [messages, setMessages] = useState<VoicemailMessage[] | null>(null);
  const [problem, setProblem] = useState<string | null>(null);
  const [removing, setRemoving] = useState<VoicemailMessage | null>(null);
  const [revision, setRevision] = useState(0);
  useEffect(() => {
    let active = true;
    const load = () => api.mailboxes.messages(mailbox.id).then(
      (items) => { if (active) { setMessages(items); setProblem(null); } },
      () => { if (active) setProblem("Messages could not be loaded. Retrying shortly…"); },
    );
    void load();
    const timer = window.setInterval(() => void load(), 10000);
    return () => { active = false; window.clearInterval(timer); };
  }, [mailbox.id, revision]);
  const remove = async (message: VoicemailMessage) => {
    try {
      await api.mailboxes.removeMessage(mailbox.id, message.id);
      setMessages((items) => items?.filter((item) => item.id !== message.id) ?? null);
      setRemoving(null);
      setRevision((value) => value + 1);
    } catch (error) { toastError(error); }
  };
  return <>
    {removing ? <Confirm title="Delete this message?" message="The recording will be permanently deleted." confirm="Delete"
      onConfirm={() => void remove(removing)} onClose={() => setRemoving(null)} /> : null}
    <div className="stack">
      {problem ? <div className="notice warn">{problem}</div> : null}
      {messages === null ? <div className="loading">Loading messages…</div> : messages.length === 0 ?
        <Empty title="No messages yet"><span>A message left here shows up as it arrives.</span></Empty> :
        messages.map((message) => <div className="card panel stack" key={message.id}>
          <div><strong>{message.caller_name || message.caller_number || "Unknown caller"}</strong>
            {message.caller_name && message.caller_number ? <span className="muted"> · {message.caller_number}</span> : null}
            {message.heard ? null : <span className="pill ok" style={{ marginLeft: 8 }}>New</span>}</div>
          <div className="muted">{new Date(message.received_at).toLocaleString()} · {duration(message.duration_ms)}
            {expiryNote(message.expires_at) ? ` · ${expiryNote(message.expires_at)}` : ""}</div>
          {/* Who left a message, when, and how long it is, are read by anybody who may read the mailbox.
              What was said is not: an operator acting as the organisation gets no player, no download and
              no delete, and the API refuses all three however this renders. */}
          {viewing ? (
            <div className="notice" title={whyUnavailable("call-content")}>
              <Icon name="shield" />
              <span>{whyUnavailable("call-content")}</span>
            </div>
          ) : (
            <>
              <audio controls preload="none" src={api.mailboxes.messageAudio(mailbox.id, message.id)} style={{ width: "100%" }} aria-label="Recorded message" />
              <div className="row">
                <a className="link" href={api.mailboxes.messageAudio(mailbox.id, message.id)} download={`voicemail-${message.id}.wav`}>Download</a>
                <button className="link danger" type="button" onClick={() => setRemoving(message)}>Delete</button>
              </div>
            </>
          )}
        </div>)}
      {messages?.length === 200 ? <span className="hint">Showing the newest 200 messages. Delete messages to see older ones.</span> : null}
    </div>
  </>;
}

/** Whether two member lists name the same users, in any order. */
export function sameMembers(one: string[], other: string[]): boolean {
  const sorted = (list: string[]) => [...new Set(list)].sort();
  const [left, right] = [sorted(one), sorted(other)];
  return left.length === right.length && left.every((user, index) => user === right[index]);
}

/** Who a mailbox's new messages are emailed to: whoever holds the extension of a mailbox of its own, the
 *  members of a shared one. Null while the users are not loaded yet. The server decides the same way when
 *  it sends; this only says it ahead of time. */
export function emailRecipients(
  extension: string | null,
  members: string[],
  extensions: Extension[],
  users: OrganisationUser[] | null,
): OrganisationUser[] | null {
  if (users === null) return null;
  const wanted = extension
    ? [extensions.find((candidate) => candidate.number === extension)?.holder].filter((id): id is string => !!id)
    : members;
  return users.filter((user) => wanted.includes(user.id));
}

const DELIVERY_HINTS: Record<EmailDelivery, string> = {
  off: "Nobody is emailed. Messages are heard here.",
  notify: "An email says who called, when and for how long, with a link to listen here. No audio leaves the PBX.",
  attach:
    "The email carries the recording itself, so what the caller said leaves this PBX by email and stays in every mailbox it reaches. Recordings over 10 MB are linked instead.",
};

export function MailboxForm({ mailbox, onClose }: { mailbox?: Mailbox; onClose: () => void }) {
  const directory = useDirectory();
  const access = useAccess();
  // The users are an administrator's alone, and the mail server is the settings section's: a member holding
  // only the mailboxes section is not asked for either.
  const mayListUsers = access.administrator;
  const mayReadMail = holds(access, "settings");
  const [name, setName] = useState(mailbox?.name ?? "");
  const [greeting, setGreeting] = useState(mailbox?.greeting ?? "");
  const [limit, setLimit] = useState(mailbox?.max_message_secs ?? null);
  const [members, setMembers] = useState<string[]>(mailbox?.members ?? []);
  const [delivery, setDelivery] = useState<EmailDelivery>(mailbox?.email_delivery ?? "off");
  const [users, setUsers] = useState<OrganisationUser[] | null>(null);
  const [mail, setMail] = useState<OrganisationMail | null>(null);
  const [busy, setBusy] = useState(false);
  // A mailbox of an extension's own is read by whoever holds the extension; only a shared one takes members.
  const shared = !mailbox?.extension;
  useEffect(() => {
    let active = true;
    if (mayListUsers) {
      api.users.list().then((people) => {
        if (active) setUsers(people.users);
      }, toastError);
    }
    if (mayReadMail) {
      api.mail.get().then((settings) => {
        if (active) setMail(settings);
      }, toastError);
    }
    return () => {
      active = false;
    };
  }, [mayListUsers, mayReadMail]);
  const recipients = emailRecipients(mailbox?.extension ?? null, members, directory.extensions, users);

  const submit = async (event: FormEvent) => {
    event.preventDefault();
    setBusy(true);
    const settings = { name, greeting: greeting || null, max_message_secs: limit, email_delivery: delivery };
    try {
      const saved = mailbox ? await api.mailboxes.update(mailbox.id, settings) : await api.mailboxes.create(settings);
      if (shared && !sameMembers(saved.members, members)) await api.mailboxes.setMembers(saved.id, members);
      await refresh("mailboxes");
      onClose();
    } catch (error) {
      toastError(error);
      setBusy(false);
    }
  };

  return (
    <Modal title={mailbox ? "Mailbox" : "New mailbox"} onClose={onClose}>
      <form className="stack" onSubmit={submit}>
        {mailbox?.extension ? (
          <Field label="Name" hint={`Extension ${mailbox.extension} owns this mailbox and names it. Rename the extension to rename it.`}>
            <input className="input" value={name} disabled readOnly />
          </Field>
        ) : (
          <Field label="Name">
            <input className="input" value={name} onChange={(event) => setName(event.target.value)} autoFocus placeholder="Main mailbox" />
          </Field>
        )}
        <Field label="Greeting" hint="Played before the beep. Without a greeting the caller hears only the beep.">
          <select className="select" value={greeting} onChange={(event) => setGreeting(event.target.value)}>
            <option value="">Beep only</option>
            {directory.prompts.map((prompt) => (
              <option key={prompt.id} value={prompt.id}>
                {prompt.name}
              </option>
            ))}
          </select>
        </Field>
        <Field label="Longest message" hint={`Between 10 and 3600 seconds. Empty means ${DEFAULT_MAX_SECS} seconds.`}>
          <input
            className="input mono"
            type="number"
            min={10}
            max={3600}
            placeholder={String(DEFAULT_MAX_SECS)}
            value={limit ?? ""}
            onChange={(event) => setLimit(event.target.value === "" ? null : Number(event.target.value))}
          />
        </Field>
        {shared && mayListUsers ? <MembersPicker users={users} members={members} onChange={setMembers} /> : null}
        {shared && !mayListUsers ? <span className="hint">An administrator chooses who this mailbox is shared with.</span> : null}
        <Field label="Email new messages" hint={DELIVERY_HINTS[delivery]}>
          <select className="select" value={delivery} onChange={(event) => setDelivery(event.target.value as EmailDelivery)}>
            <option value="off">Off</option>
            <option value="notify">Notify only</option>
            <option value="attach">Attach the recording</option>
          </select>
        </Field>
        {delivery === "off" || !mayListUsers ? null : (
          <EmailNotices extension={mailbox?.extension ?? null} recipients={recipients} mail={mail} />
        )}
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

/** Who a new message would be emailed to, and a warning when nothing would be sent at all: nobody to send
 *  it to, or no mail server set up for the organisation or the instance. */
export function EmailNotices({
  extension,
  recipients,
  mail,
}: {
  extension: string | null;
  recipients: OrganisationUser[] | null;
  mail: OrganisationMail | null;
}) {
  const noServer = mail !== null && mail.leaves_through === null;
  let who: ReactNode;
  if (recipients === null) who = <span className="hint">Loading who it goes to…</span>;
  else if (recipients.length === 0)
    who = (
      <div className="notice warn">
        {extension
          ? `Nobody holds extension ${extension}, so nobody is emailed. Give the extension to somebody under Extensions.`
          : "This mailbox is shared with nobody yet, so nobody is emailed. Tick the members above."}
      </div>
    );
  else
    who = (
      <span className="hint">
        Goes to {recipients.map((user) => `${user.name} (${user.email})`).join(", ")}.
      </span>
    );
  return (
    <>
      {who}
      {noServer ? (
        <div className="notice warn">
          No mail server is set up for this organisation or for the PBX as a whole, so nothing will be sent. Set one up
          under Settings.
        </div>
      ) : null}
    </>
  );
}

/** Who reads a shared mailbox besides the administrators, picked from the organisation's users. Each one
 *  listed hears its messages and sees the calls that ended in it; nobody else does. */
function MembersPicker({
  users,
  members,
  onChange,
}: {
  users: OrganisationUser[] | null;
  members: string[];
  onChange: (members: string[]) => void;
}) {
  const toggle = (id: string, on: boolean) =>
    onChange(on ? [...members.filter((member) => member !== id), id] : members.filter((member) => member !== id));
  // Only members need it given: an administrator reads every mailbox already.
  const candidates = users?.filter((user) => user.role === "member") ?? [];

  return (
    <Field
      label="Shared with"
      hint="The members who hear this mailbox's messages and see the calls that end in it. Administrators always can."
    >
      {users === null ? (
        <span className="hint">Loading…</span>
      ) : candidates.length === 0 ? (
        <span className="hint">The organisation has no members to share it with yet.</span>
      ) : (
        <div className="stack-tight">
          {candidates.map((user) => (
            <label key={user.id} className="row" style={{ gap: 8 }}>
              <input
                type="checkbox"
                checked={members.includes(user.id)}
                onChange={(event) => toggle(user.id, event.target.checked)}
              />
              <span>{user.name}</span>
              <span className="faint">{user.email}</span>
            </label>
          ))}
        </div>
      )}
    </Field>
  );
}
