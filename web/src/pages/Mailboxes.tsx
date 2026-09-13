import { type FormEvent, useState } from "react";
import { api } from "../api/client";
import type { Mailbox } from "../api/types";
import { Field } from "../components/Fields";
import { Icon } from "../components/Icon";
import { Confirm, Modal } from "../components/Modal";
import { Empty, Topbar } from "../components/Page";
import { toast, toastError } from "../components/Toasts";
import { refresh, useDirectory } from "../directory";
import { duration } from "../format";

const DEFAULT_MAX_SECS = 180;

export function Mailboxes() {
  const directory = useDirectory();
  const [editing, setEditing] = useState<Mailbox | "new" | null>(null);
  const [removing, setRemoving] = useState<Mailbox | null>(null);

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
        <div className="notice warn">
          <Icon name="warning" />
          <span>
            Mailboxes can be built and reached by a flow in simulation. Recording messages needs a siphon-sip that can
            answer a call with media and record it, which the connected version cannot do yet: a live call reaching a
            voicemail block ends with an error its trace explains.
          </span>
        </div>
        <div className="card" style={{ overflow: "hidden" }}>
          {!directory.loaded ? (
            <div className="loading">Loading…</div>
          ) : directory.mailboxes.length === 0 ? (
            <Empty title="No mailboxes yet">
              <span>A voicemail block records into a mailbox, with its own greeting and length limit.</span>
            </Empty>
          ) : (
            <table className="table">
              <thead>
                <tr>
                  <th>Mailbox</th>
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
                      <td style={{ fontWeight: 500 }}>{mailbox.name}</td>
                      <td className="muted">{greeting ? greeting.name : <span className="faint">the standard greeting</span>}</td>
                      <td className="mono muted">
                        {duration((mailbox.max_message_secs ?? DEFAULT_MAX_SECS) * 1000)}
                        {mailbox.max_message_secs === null ? <span className="faint"> · default</span> : null}
                      </td>
                      <td className="actions">
                        <button className="link" type="button" onClick={() => setEditing(mailbox)}>
                          Edit
                        </button>
                        <button className="link danger" style={{ marginLeft: 14 }} type="button" onClick={() => setRemoving(mailbox)}>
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
      {removing ? (
        <Confirm
          title={`Delete “${removing.name}”?`}
          message="A flow that records into it keeps it."
          confirm="Delete"
          onConfirm={() => void remove(removing)}
          onClose={() => setRemoving(null)}
        />
      ) : null}
    </>
  );
}

function MailboxForm({ mailbox, onClose }: { mailbox?: Mailbox; onClose: () => void }) {
  const directory = useDirectory();
  const [name, setName] = useState(mailbox?.name ?? "");
  const [greeting, setGreeting] = useState(mailbox?.greeting ?? "");
  const [limit, setLimit] = useState(mailbox?.max_message_secs ?? null);
  const [busy, setBusy] = useState(false);

  const submit = async (event: FormEvent) => {
    event.preventDefault();
    setBusy(true);
    const settings = { name, greeting: greeting || null, max_message_secs: limit };
    try {
      if (mailbox) await api.mailboxes.update(mailbox.id, settings);
      else await api.mailboxes.create(settings);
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
        <Field label="Name">
          <input className="input" value={name} onChange={(event) => setName(event.target.value)} autoFocus placeholder="Main mailbox" />
        </Field>
        <Field label="Greeting" hint="Played before the beep. Without one the caller hears the standard greeting.">
          <select className="select" value={greeting} onChange={(event) => setGreeting(event.target.value)}>
            <option value="">The standard greeting</option>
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
