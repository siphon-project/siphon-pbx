// A queue's form: how it offers calls to its agents, how long callers wait, what they hear, and who
// the agents are. The Queues page shows it beside its list, and the flow editor in a drawer over the
// inspector, so a queue block gets a new queue without leaving the flow.

import { useState } from "react";
import { api } from "../api/client";
import type { QueueRecord, QueueSettings, QueueStrategy } from "../api/types";
import { Field, NumberInput, SwitchRow } from "../components/Fields";
import { Icon } from "../components/Icon";
import { Confirm } from "../components/Modal";
import { toast, toastError } from "../components/Toasts";
import { refresh, remember, useDirectory } from "../directory";
import type { Frame } from "./frame";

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

/** Edits a saved queue, or a new one (`record` null) that Save creates. */
export function QueueEditor({
  record,
  frame: Frame,
  onClose,
  onCreated,
}: {
  record: QueueRecord | null;
  frame: Frame;
  onClose: () => void;
  /** Told of the queue Save created, before the form closes. */
  onCreated?: (created: QueueRecord) => void;
}) {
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
      const saved = record ? await api.queues.update(record.id, settings) : await api.queues.create(settings);
      remember("queues", saved);
      await refresh("queues");
      toast(record ? "Queue saved" : "Queue created");
      if (!record) onCreated?.(saved);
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
  const freeBots = directory.voiceBots.filter((bot) => !settings.members.some((member) => member.bot === bot.id));

  return (
    <Frame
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
          <NumberInput value={settings.agent_retry_secs} min={1} max={300} suffix="s" onChange={(value) => update({ agent_retry_secs: value ?? 1 })} />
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
              {/* Said here because this is where somebody turns it on. The place is recorded against
                  the call either way; what it cannot do is be read out, because speaking a number needs
                  number audio and prompts are recordings. The flow editor repeats it as a warning at
                  publish time, next to the queue block. */}
              {settings.announcements.position ? (
                <span className="hint">
                  A caller&rsquo;s place is recorded against their call, not read out to them: speaking a
                  number needs number audio, which this release has none of. The announcement prompt
                  above is played on schedule as usual.
                </span>
              ) : null}
            </div>
          </div>
        ) : null}
      </div>

      <div className="stack-tight">
        <span className="section-title">Agents</span>
        {settings.members.length === 0 ? <span className="hint">Nobody yet. A queue with no agents sends callers straight to failover.</span> : null}
        {settings.members.map((member, index) => {
          const extension = directory.extensions.find((candidate) => candidate.number === member.extension);
          const bot = member.bot === undefined ? undefined : directory.voiceBots.find((candidate) => candidate.id === member.bot);
          const isBot = member.bot !== undefined;
          return (
            <div key={member.extension ?? member.bot} className="rule-row">
              <span className="row" style={{ flex: 1, gap: 8, minWidth: 0 }}>
                {isBot ? (
                  <>
                    <span className="mono">bot</span>
                    <span className="muted" style={{ overflow: "hidden", textOverflow: "ellipsis", whiteSpace: "nowrap" }}>
                      {bot?.name ?? "unknown voice bot"}
                    </span>
                  </>
                ) : (
                  <>
                    <span className="mono">{member.extension}</span>
                    <span className="muted" style={{ overflow: "hidden", textOverflow: "ellipsis", whiteSpace: "nowrap" }}>
                      {extension?.name ?? "unknown extension"}
                    </span>
                  </>
                )}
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
              {isBot ? (
                <label className="row" style={{ gap: 6, fontSize: 12.5, whiteSpace: "nowrap" }}>
                  <span className="faint">calls at once</span>
                  <input
                    className="input mono"
                    style={{ width: 70 }}
                    type="number"
                    min={1}
                    max={1000}
                    placeholder="any"
                    value={member.max_concurrent ?? ""}
                    onChange={(event) =>
                      update({
                        members: settings.members.map((candidate, other) =>
                          other === index
                            ? { ...candidate, max_concurrent: event.target.value === "" ? null : Math.max(1, Math.min(1000, Number(event.target.value) || 1)) }
                            : candidate,
                        ),
                      })
                    }
                  />
                </label>
              ) : (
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
              )}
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
        {free.length || freeBots.length ? (
          <select
            className="select"
            value=""
            onChange={(event) => {
              const [kind, ...rest] = event.target.value.split(":");
              const id = rest.join(":");
              if (!id) return;
              update({
                members: [
                  ...settings.members,
                  kind === "bot" ? { bot: id, priority: 1, dynamic: false, max_concurrent: null } : { extension: id, priority: 1, dynamic: false },
                ],
              });
            }}
          >
            <option value="">Add an agent…</option>
            {free.length ? (
              <optgroup label="Phones">
                {free.map((extension) => (
                  <option key={extension.number} value={`extension:${extension.number}`}>
                    {extension.number} · {extension.name}
                  </option>
                ))}
              </optgroup>
            ) : null}
            {freeBots.length ? (
              <optgroup label="Voice bots">
                {freeBots.map((bot) => (
                  <option key={bot.id} value={`bot:${bot.id}`}>
                    {bot.name}
                  </option>
                ))}
              </optgroup>
            ) : null}
          </select>
        ) : null}
        <span className="hint">
          An agent who logs in takes queue calls only while logged in; the others always do. A voice bot answers the moment it is offered a caller,
          takes up to its limit at once (counted across every flow it serves) and has no wrap-up.
        </span>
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
    </Frame>
  );
}

function strip(record: QueueRecord): QueueSettings {
  const { id, updated_at, ...settings } = record;
  void id;
  void updated_at;
  return settings;
}
