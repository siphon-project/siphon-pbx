import { useCallback, useEffect, useState } from "react";
import { api } from "../api/client";
import type { TransferDestination, TransferSettingsView, TransferTarget } from "../api/types";
import { refresh, useDirectory } from "../directory";
import {
  MODES,
  TARGET_KINDS,
  type TargetKind,
  anyNumberRefused,
  blankDestination,
  emptyTarget,
  kindOf,
  withMode,
} from "../transferDestinations";
import { unavailable, useViewing } from "../view";
import { Field } from "./Fields";
import { Icon } from "./Icon";
import { toast, toastError } from "./Toasts";

/** Where the organisation's voice bot may hand a caller on: its named destinations, and whether it may name any
 *  number. A bot is told each destination's name and description, never where it leads. */
export function TransferDestinationsCard() {
  const [stored, setStored] = useState<TransferSettingsView | null>(null);
  const [destinations, setDestinations] = useState<TransferDestination[]>([]);
  const [anyNumber, setAnyNumber] = useState(false);
  const [holdPrompt, setHoldPrompt] = useState<string | null>(null);
  const [silentHold, setSilentHold] = useState(false);
  const [bridgeTone, setBridgeTone] = useState(false);
  const [busy, setBusy] = useState(false);
  const viewing = useViewing();
  const directory = useDirectory();

  const load = useCallback(async () => {
    try {
      const read = await api.transferDestinations.get();
      setStored(read);
      setDestinations(read.destinations);
      setAnyNumber(read.allow_any_number);
      setHoldPrompt(read.hold_prompt);
      setSilentHold(read.silent_hold);
      setBridgeTone(read.bridge_tone);
    } catch (error) {
      toastError(error);
    }
  }, []);

  useEffect(() => {
    void load();
  }, [load]);

  const update = (index: number, destination: TransferDestination) =>
    setDestinations(destinations.map((candidate, other) => (other === index ? destination : candidate)));

  const save = async () => {
    setBusy(true);
    try {
      const written = await api.transferDestinations.set({
        destinations: destinations.map((destination) => ({
          ...destination,
          name: destination.name.trim(),
          description: destination.description.trim(),
        })),
        allow_any_number: anyNumber,
        hold_prompt: holdPrompt,
        silent_hold: silentHold,
        bridge_tone: bridgeTone,
      });
      setStored(written);
      setDestinations(written.destinations);
      setAnyNumber(written.allow_any_number);
      setHoldPrompt(written.hold_prompt);
      setSilentHold(written.silent_hold);
      setBridgeTone(written.bridge_tone);
      toast("Transfer destinations saved");
      await refresh("transferDestinations");
    } catch (error) {
      if (anyNumberRefused(error)) toast("Not saved: the operator does not let organisations allow any number.", { error: true });
      else toastError(error);
    } finally {
      setBusy(false);
    }
  };

  const permitted = stored?.any_number_permitted ?? true;
  return (
    <div className="card panel stack">
      <div className="panel-head">
        <h2>Transfer destinations</h2>
      </div>
      <p className="muted" style={{ margin: 0 }}>
        Where a voice bot may hand a caller on. The bot is told each destination's name and description and
        chooses one by name; it is never told where a destination leads. A voice block in a flow can narrow its bot
        to some of them.
      </p>
      {!stored ? (
        <div className="loading">Loading…</div>
      ) : (
        <>
          {destinations.map((destination, index) => (
            <DestinationRow
              key={index}
              destination={destination}
              onChange={(changed) => update(index, changed)}
              onRemove={() => setDestinations(destinations.filter((_, other) => other !== index))}
              extensions={directory.extensions.map((extension) => ({ value: extension.number, label: `${extension.number} ${extension.name}` }))}
              queues={directory.queues.map((queue) => ({ value: queue.id, label: queue.name }))}
            />
          ))}
          <div>
            <button className="btn small" type="button" onClick={() => setDestinations([...destinations, blankDestination()])}>
              <Icon name="plus" /> Add a destination
            </button>
          </div>
          <label className="row" style={{ gap: 8 }}>
            <input
              type="checkbox"
              checked={anyNumber && permitted}
              disabled={!permitted}
              onChange={(event) => setAnyNumber(event.target.checked)}
            />
            Let the bot send a caller to any number, through this organisation's outbound flow
          </label>
          <Field
            label="On hold during a warm transfer"
            hint="What the caller hears, over and over, while the bot asks the destination whether it takes the call."
          >
            <select
              className="select"
              value={holdPrompt ?? ""}
              onChange={(event) => setHoldPrompt(event.target.value === "" ? null : event.target.value)}
            >
              <option value="">{silentHold ? "Silence" : "Ringback tone"}</option>
              {directory.prompts.map((prompt) => (
                <option key={prompt.id} value={prompt.id}>
                  {prompt.name}
                </option>
              ))}
            </select>
          </Field>
          <label className="row" style={{ gap: 8 }}>
            <input
              type="checkbox"
              checked={silentHold}
              disabled={holdPrompt !== null}
              onChange={(event) => setSilentHold(event.target.checked)}
            />
            Silence instead of ringback when no hold prompt is set
          </label>
          <label className="row" style={{ gap: 8 }}>
            <input type="checkbox" checked={bridgeTone} onChange={(event) => setBridgeTone(event.target.checked)} />
            Beep to the caller when the transfer connects
          </label>
          {!permitted ? (
            <div className="notice warn">
              <Icon name="warning" />
              <span>The operator does not let organisations allow any number, so the bot is told it may not name one.</span>
            </div>
          ) : null}
          <div className="panel-foot">
            <button
              className="btn primary"
              type="button"
              disabled={busy}
              onClick={() => void save()}
              {...unavailable(viewing, "destructive")}
            >
              {busy ? "Saving…" : "Save destinations"}
            </button>
          </div>
        </>
      )}
    </div>
  );
}

interface Choice {
  value: string;
  label: string;
}

function DestinationRow({
  destination,
  onChange,
  onRemove,
  extensions,
  queues,
}: {
  destination: TransferDestination;
  onChange: (destination: TransferDestination) => void;
  onRemove: () => void;
  extensions: Choice[];
  queues: Choice[];
}) {
  const kind = kindOf(destination.target);
  const setTarget = (target: TransferTarget) => onChange({ ...destination, target });
  return (
    <div className="card stack" style={{ padding: 12 }}>
      <div className="row" style={{ flexWrap: "wrap", alignItems: "flex-end" }}>
        <Field label="Name" hint="What the bot names to choose it: lowercase letters, digits, - and _.">
          <input
            className="input mono"
            value={destination.name}
            placeholder="support"
            onChange={(event) => onChange({ ...destination, name: event.target.value })}
          />
        </Field>
        <Field label="Leads to">
          <select
            className="select"
            value={kind}
            onChange={(event) => setTarget(emptyTarget(event.target.value as TargetKind))}
          >
            {TARGET_KINDS.map((entry) => (
              <option key={entry.kind} value={entry.kind}>
                {entry.label}
              </option>
            ))}
          </select>
        </Field>
        <TargetInput target={destination.target} onChange={setTarget} extensions={extensions} queues={queues} />
        <button className="btn small" type="button" aria-label={`Remove ${destination.name || "this destination"}`} title="Remove" onClick={onRemove}>
          <Icon name="trash" />
        </button>
      </div>
      <Field label="What it is for" hint="What the bot is told about it, so it can tell callers and choose well.">
        <input
          className="input"
          value={destination.description}
          onChange={(event) => onChange({ ...destination, description: event.target.value })}
        />
      </Field>
      <Field label="The bot may hand a caller over">
        <span className="stack-tight">
          {MODES.map((entry) => (
            <label key={entry.mode} className="row" style={{ gap: 8 }} title={entry.means}>
              <input
                type="checkbox"
                checked={destination.modes.includes(entry.mode)}
                onChange={(event) => onChange({ ...destination, modes: withMode(destination.modes, entry.mode, event.target.checked) })}
              />
              {entry.label}: <span className="muted">{entry.means}</span>
            </label>
          ))}
        </span>
      </Field>
    </div>
  );
}

function TargetInput({
  target,
  onChange,
  extensions,
  queues,
}: {
  target: TransferTarget;
  onChange: (target: TransferTarget) => void;
  extensions: Choice[];
  queues: Choice[];
}) {
  const pick = (value: string, choices: Choice[], set: (value: string) => void) => (
    <select className="select" value={value} onChange={(event) => set(event.target.value)}>
      <option value="">Choose…</option>
      {choices.map((choice) => (
        <option key={choice.value} value={choice.value}>
          {choice.label}
        </option>
      ))}
    </select>
  );
  if ("extension" in target) {
    return <Field label="Extension">{pick(target.extension, extensions, (extension) => onChange({ extension }))}</Field>;
  }
  if ("queue" in target) {
    return <Field label="Queue">{pick(target.queue, queues, (queue) => onChange({ queue }))}</Field>;
  }
  if ("number" in target) {
    return (
      <Field label="Number" hint="As a phone here would dial it.">
        <input className="input mono" value={target.number} placeholder="+15550100" onChange={(event) => onChange({ number: event.target.value })} />
      </Field>
    );
  }
  const members = target.ring_group;
  return (
    <Field label="Extensions" hint="Rung together.">
      <span className="stack-tight">
        {extensions.map((choice) => (
          <label key={choice.value} className="row" style={{ gap: 8 }}>
            <input
              type="checkbox"
              checked={members.includes(choice.value)}
              onChange={(event) =>
                onChange({
                  ring_group: event.target.checked
                    ? [...members, choice.value]
                    : members.filter((member) => member !== choice.value),
                })
              }
            />
            {choice.label}
          </label>
        ))}
      </span>
    </Field>
  );
}
