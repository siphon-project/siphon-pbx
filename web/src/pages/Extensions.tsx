import { type FormEvent, useState } from "react";
import { api } from "../api/client";
import type { Extension } from "../api/types";
import { Field } from "../components/Fields";
import { Icon } from "../components/Icon";
import { Confirm, Modal } from "../components/Modal";
import { Empty, Topbar } from "../components/Page";
import { toast, toastError } from "../components/Toasts";
import { refresh, useDirectory } from "../directory";
import { avatarTint, initials } from "../format";

export function Extensions() {
  const directory = useDirectory();
  const [adding, setAdding] = useState(false);
  const [editing, setEditing] = useState<Extension | null>(null);
  const [removing, setRemoving] = useState<Extension | null>(null);
  const [filter, setFilter] = useState("");

  const shown = directory.extensions.filter((extension) => {
    const needle = filter.trim().toLowerCase();
    return !needle || extension.number.includes(needle) || extension.name.toLowerCase().includes(needle);
  });

  const remove = async (extension: Extension) => {
    try {
      await api.extensions.remove(extension.number);
      await refresh("extensions");
      toast(`Extension ${extension.number} deleted`);
    } catch (error) {
      toastError(error);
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
        <div className="card" style={{ overflow: "hidden" }}>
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
                  <th />
                </tr>
              </thead>
              <tbody>
                {shown.map((extension) => (
                  <tr key={extension.number}>
                    <td>
                      <span className="row" style={{ gap: 10 }}>
                        <span className="avatar" style={avatarTint(extension.number)}>
                          {initials(extension.name)}
                        </span>
                        <span style={{ fontWeight: 500 }}>{extension.name}</span>
                      </span>
                    </td>
                    <td className="mono muted">{extension.number}</td>
                    <td className="actions">
                      <button className="link" type="button" onClick={() => setEditing(extension)}>
                        Rename
                      </button>
                      <button className="link danger" type="button" style={{ marginLeft: 14 }} onClick={() => setRemoving(extension)}>
                        Delete
                      </button>
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          )}
        </div>
      </div>
      {adding ? <AddExtensions onClose={() => setAdding(false)} /> : null}
      {editing ? <RenameExtension extension={editing} onClose={() => setEditing(null)} /> : null}
      {removing ? (
        <Confirm
          title={`Delete extension ${removing.number}?`}
          message={`${removing.name} will no longer be reachable. A flow or queue that rings it keeps it.`}
          confirm="Delete"
          onConfirm={() => void remove(removing)}
          onClose={() => setRemoving(null)}
        />
      ) : null}
    </>
  );
}

function AddExtensions({ onClose }: { onClose: () => void }) {
  const [first, setFirst] = useState("");
  const [count, setCount] = useState(1);
  const [names, setNames] = useState("");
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
        await api.extensions.create({ number, name: nameList[index] || `Extension ${number}` });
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
