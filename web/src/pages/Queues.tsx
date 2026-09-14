import { useState } from "react";
import { api } from "../api/client";
import type { QueueRecord, QueueSettings, QueueStrategy } from "../api/types";
import { EditorPanel } from "../components/EditorPanel";
import { Field, NumberInput, SwitchRow } from "../components/Fields";
import { Icon } from "../components/Icon";
import { Confirm } from "../components/Modal";
import { Empty, Topbar } from "../components/Page";
import { toast, toastError } from "../components/Toasts";
import { refresh, useDirectory } from "../directory";
import { duration } from "../format";

export const STRATEGIES: { value: QueueStrategy; label: string; hint: string }[] = [
  { value: "ring_all", label: "Ring everyone", hint: "Every free agent rings; the first to answer takes the call." },
  { value: "linear", label: "In member order", hint: "The first free agent in the list, every time." },
  { value: "least_recent", label: "Least recently called", hint: "The agent who has been idle longest rings next." },
  { value: "fewest_calls", label: "Fewest calls", hint: "The agent who has answered the fewest queue calls." },
];

/** A queue not saved yet: the usual timings, no agents, and no name. */
function newQueue(): QueueSettings {
  return {
    name: "",
    strategy: "least_recent",
    max_wait_secs: 180,
    join_when_empty: true,
    leave_when_empty: false,
    hold_music: null,
    announcements: null,
    agent_ring_secs: 20,
    agent_retry_secs: 5,
    wrap_up_secs: 15,
    members: [],
  };
}

/** What the panel beside the list shows: nothing, a new queue not saved yet, or a saved one. */
type Opened = null | "new" | { id: string };

export function Queues() {
  const directory = useDirectory();
  const [opened, setOpened] = useState<Opened>(null);

  const openedId = opened !== null && opened !== "new" ? opened.id : null;
  const record = directory.queues.find((queue) => queue.id === openedId) ?? null;
  const close = () => setOpened(null);
  return (
    <>
      <Topbar
        title="Queues"
        note={directory.loaded ? `${directory.queues.length} queues` : undefined}
        actions={
          <button className="btn primary" type="button" onClick={() => setOpened("new")}>
            <Icon name="plus" size={14} strokeWidth={1.8} />
            New queue
          </button>
        }
      />
      <div className="page">
        {!directory.loaded ? (
          <div className="loading">Loading…</div>
        ) : directory.queues.length === 0 && opened !== "new" ? (
          <div className="card">
            <Empty title="No queues yet">
              <span>A queue holds callers in line and offers them to the agents you list, by the rule you pick.</span>
              <button className="btn primary" type="button" onClick={() => setOpened("new")}>
                New queue
              </button>
            </Empty>
          </div>
        ) : (
          <div className="split">
            <div className="stack-tight">
              {directory.queues.length === 0 ? (
                <div className="card">
                  <Empty title="No queues yet">
                    <span>A queue holds callers in line and offers them to the agents you list, by the rule you pick.</span>
                  </Empty>
                </div>
              ) : null}
              {directory.queues.map((queue) => (
                <button
                  key={queue.id}
                  type="button"
                  className={queue.id === openedId ? "card panel card-choice selected" : "card panel card-choice"}
                  onClick={() => setOpened({ id: queue.id })}
                >
                  <div className="row">
                    <span className="tile t-people">
                      <Icon name="queue" size={14} />
                    </span>
                    <span style={{ fontWeight: 600 }}>{queue.name}</span>
                  </div>
                  <div className="faint mono" style={{ fontSize: 11.5, marginTop: 8 }}>
                    {STRATEGIES.find((entry) => entry.value === queue.strategy)?.label.toLowerCase()} · {queue.members.length} agents · max wait{" "}
                    {duration(queue.max_wait_secs * 1000)}
                  </div>
                </button>
              ))}
            </div>
            {opened === "new" ? (
              <QueueEditor key="new" record={null} onClose={close} />
            ) : record ? (
              <QueueEditor key={record.id} record={record} onClose={close} />
            ) : (
              <div className="card panel hint">Pick a queue to see or change it, or make a new one.</div>
            )}
          </div>
        )}
      </div>
    </>
  );
}

/** Edits a saved queue, or a new one (`record` null) that Save creates. */
function QueueEditor({ record, onClose }: { record: QueueRecord | null; onClose: () => void }) {
  const directory = useDirectory();
  const [settings, setSettings] = useState<QueueSettings>(() => (record ? strip(record) : newQueue()));
  const [removing, setRemoving] = useState(false);
  const [busy, setBusy] = useState(false);
  const changed = record === null || JSON.stringify(settings) !== JSON.stringify(strip(record));
  const ready = settings.name.trim() !== "";

  const update = (patch: Partial<QueueSettings>) => setSettings({ ...settings, ...patch });

  const save = async () => {
    setBusy(true);
    try {
      if (record) await api.queues.update(record.id, settings);
      else await api.queues.create(settings);
      await refresh("queues");
      toast(record ? "Queue saved" : "Queue created");
      onClose();
    } catch (error) {
      toastError(error);
      setBusy(false);
    }
  };

  const remove = async () => {
    if (!record) return;
    try {
      await api.queues.remove(record.id);
      await refresh("queues");
      onClose();
      toast(`“${record.name}” deleted`);
    } catch (error) {
      toastError(error);
    }
  };

  const free = directory.extensions.filter((extension) => !settings.members.some((member) => member.extension === extension.number));

  return (
    <EditorPanel
      title={record ? record.name : "New queue"}
      onClose={onClose}
      footer={
        <>
          {record ? (
            <button className="btn danger" type="button" style={{ marginRight: "auto" }} onClick={() => setRemoving(true)}>
              Delete
            </button>
          ) : null}
          <button className="btn" type="button" onClick={onClose}>
            Cancel
          </button>
          <button className="btn primary" type="button" disabled={!changed || !ready || busy} onClick={() => void save()}>
            {busy ? "Saving…" : !record ? "Save queue" : changed ? "Save changes" : "Saved"}
          </button>
        </>
      }
    >
      <div className="grid-2">
        <Field label="Name">
          <input
            className="input"
            value={settings.name}
            placeholder="Sales"
            autoFocus={!record}
            onChange={(event) => update({ name: event.target.value })}
          />
        </Field>
        <Field label="Who rings first" hint={STRATEGIES.find((entry) => entry.value === settings.strategy)?.hint}>
          <select className="select" value={settings.strategy} onChange={(event) => update({ strategy: event.target.value as QueueStrategy })}>
            {STRATEGIES.map((strategy) => (
              <option key={strategy.value} value={strategy.value}>
                {strategy.label}
              </option>
            ))}
          </select>
        </Field>
      </div>

      <div className="grid-2">
        <Field label="Longest wait" hint="Then the caller leaves through the queue block's failover port.">
          <NumberInput value={settings.max_wait_secs} min={10} max={7200} suffix="s" onChange={(value) => update({ max_wait_secs: value ?? 10 })} />
        </Field>
        <Field label="Ring each agent for">
          <NumberInput value={settings.agent_ring_secs} min={5} max={300} suffix="s" onChange={(value) => update({ agent_ring_secs: value ?? 5 })} />
        </Field>
        <Field
          label="Retry an agent after"
          hint="An agent who lets an offered call ring out, or is busy or unreachable when offered one, gets no call from this queue for this long. Other free agents are tried meanwhile."
        >
          <NumberInput value={settings.agent_retry_secs} min={0} max={300} suffix="s" onChange={(value) => update({ agent_retry_secs: value ?? 0 })} />
        </Field>
        <Field label="Wrap-up after a call">
          <NumberInput value={settings.wrap_up_secs} min={0} max={3600} suffix="s" onChange={(value) => update({ wrap_up_secs: value ?? 0 })} />
        </Field>
      </div>

      <div className="stack-tight">
        <SwitchRow
          label="Let callers join when nobody is staffing it"
          on={settings.join_when_empty}
          onChange={(on) => update({ join_when_empty: on })}
        />
        <SwitchRow
          label="Send waiting callers away when the last agent leaves"
          on={settings.leave_when_empty}
          onChange={(on) => update({ leave_when_empty: on })}
        />
      </div>

      <Field label="Hold music" hint="A prompt that loops while people wait.">
        <select className="select" value={settings.hold_music ?? ""} onChange={(event) => update({ hold_music: event.target.value || null })}>
          <option value="">None</option>
          {directory.prompts.map((prompt) => (
            <option key={prompt.id} value={prompt.id}>
              {prompt.name}
            </option>
          ))}
        </select>
      </Field>

      <div className="stack-tight">
        <SwitchRow
          label="Say something now and then"
          on={settings.announcements !== null}
          onChange={(on) => update({ announcements: on ? { every_secs: 30, position: true, prompt: null } : null })}
        />
        {settings.announcements ? (
          <div className="grid-2" style={{ marginTop: 8 }}>
            <Field label="Every">
              <NumberInput
                value={settings.announcements.every_secs}
                min={10}
                max={3600}
                suffix="s"
                onChange={(value) =>
                  update({ announcements: { ...settings.announcements, every_secs: value ?? 10, position: settings.announcements?.position ?? true, prompt: settings.announcements?.prompt ?? null } })
                }
              />
            </Field>
            <Field label="Prompt">
              <select
                className="select"
                value={settings.announcements.prompt ?? ""}
                onChange={(event) =>
                  update({
                    announcements: {
                      every_secs: settings.announcements?.every_secs ?? 30,
                      position: settings.announcements?.position ?? true,
                      prompt: event.target.value || null,
                    },
                  })
                }
              >
                <option value="">None</option>
                {directory.prompts.map((prompt) => (
                  <option key={prompt.id} value={prompt.id}>
                    {prompt.name}
                  </option>
                ))}
              </select>
            </Field>
            <div style={{ gridColumn: "1 / -1" }}>
              <SwitchRow
                label="Tell callers their place in line"
                on={settings.announcements.position}
                onChange={(on) =>
                  update({
                    announcements: {
                      every_secs: settings.announcements?.every_secs ?? 30,
                      position: on,
                      prompt: settings.announcements?.prompt ?? null,
                    },
                  })
                }
              />
            </div>
          </div>
        ) : null}
      </div>

      <div className="stack-tight">
        <span className="section-title">Agents</span>
        {settings.members.length === 0 ? <span className="hint">Nobody yet. A queue with no agents sends callers straight to failover.</span> : null}
        {settings.members.map((member, index) => {
          const extension = directory.extensions.find((candidate) => candidate.number === member.extension);
          return (
            <div key={member.extension} className="rule-row">
              <span className="row" style={{ flex: 1, gap: 8, minWidth: 0 }}>
                <span className="mono">{member.extension}</span>
                <span className="muted" style={{ overflow: "hidden", textOverflow: "ellipsis", whiteSpace: "nowrap" }}>
                  {extension?.name ?? "unknown extension"}
                </span>
              </span>
              <label className="row" style={{ gap: 6, fontSize: 12.5 }}>
                <span className="faint">priority</span>
                <input
                  className="input mono"
                  style={{ width: 58 }}
                  type="number"
                  min={1}
                  max={9}
                  value={member.priority}
                  onChange={(event) =>
                    update({
                      members: settings.members.map((candidate, other) =>
                        other === index ? { ...candidate, priority: Math.max(1, Math.min(9, Number(event.target.value) || 1)) } : candidate,
                      ),
                    })
                  }
                />
              </label>
              <label className="row" style={{ gap: 6, fontSize: 12.5, whiteSpace: "nowrap" }}>
                <input
                  type="checkbox"
                  checked={member.dynamic}
                  onChange={(event) =>
                    update({
                      members: settings.members.map((candidate, other) => (other === index ? { ...candidate, dynamic: event.target.checked } : candidate)),
                    })
                  }
                />
                logs in
              </label>
              <button
                className="ghost"
                type="button"
                aria-label="Remove agent"
                onClick={() => update({ members: settings.members.filter((_, other) => other !== index) })}
              >
                <Icon name="trash" size={14} />
              </button>
            </div>
          );
        })}
        {free.length ? (
          <select
            className="select"
            value=""
            onChange={(event) => {
              if (!event.target.value) return;
              update({ members: [...settings.members, { extension: event.target.value, priority: 1, dynamic: false }] });
            }}
          >
            <option value="">Add an agent…</option>
            {free.map((extension) => (
              <option key={extension.number} value={extension.number}>
                {extension.number} · {extension.name}
              </option>
            ))}
          </select>
        ) : null}
        <span className="hint">An agent who logs in takes queue calls only while logged in; the others always do.</span>
      </div>

      {record && removing ? (
        <Confirm
          title={`Delete “${record.name}”?`}
          message="Are you sure you want to delete this queue?"
          confirm="Delete"
          onConfirm={() => void remove()}
          onClose={() => setRemoving(false)}
        />
      ) : null}
    </EditorPanel>
  );
}

function strip(record: QueueRecord): QueueSettings {
  const { id, updated_at, ...settings } = record;
  void id;
  void updated_at;
  return settings;
}
