// "What happens if this number calls on Sunday at 18:05 and presses 1?" The panel scripts the call,
// the server runs it through the same engine the live path will use, and the answer is a path
// through the flow with timings.

import { useEffect, useMemo, useState } from "react";
import { api } from "../api/client";
import type { Phone, PhoneState, Simulation, TraceEntry } from "../api/types";
import { outcomeView } from "../callLog";
import { Icon } from "../components/Icon";
import { toastError } from "../components/Toasts";
import type { Directory } from "../directory";
import { blockInfo } from "../flow/catalogue";
import type { Flow } from "../flow/model";
import { flowLabel } from "../goToFlow";
import { dialledNumbers, REJECT_CAUSE_LABELS } from "../flow/model";
import { duration, offset } from "../format";
import { blockTitle } from "./summary";

export interface Scenario {
  caller_number: string;
  local_time: string;
  dialled_number: string;
  keys: string;
  phones: Record<string, Phone>;
  hang_up_after: number | null;
}

const PHONE_STATES: { value: PhoneState; label: string }[] = [
  { value: "available", label: "Free" },
  { value: "busy", label: "On a call" },
  { value: "unavailable", label: "Away" },
];

function nowLocal(): string {
  const now = new Date();
  const pad = (value: number) => String(value).padStart(2, "0");
  return `${now.getFullYear()}-${pad(now.getMonth() + 1)}-${pad(now.getDate())}T${pad(now.getHours())}:${pad(now.getMinutes())}`;
}

export function blankScenario(flow: Flow): Scenario {
  const inbound = flow.nodes.find((node) => node.block.type === "inbound");
  const number = inbound?.block.type === "inbound" ? (dialledNumbers(inbound.block)[0] ?? "") : "";
  return {
    caller_number: "+15550142",
    local_time: nowLocal(),
    dialled_number: number,
    keys: "",
    phones: {},
    hang_up_after: null,
  };
}

/** Every extension the flow can ring, including through its queues. */
export function extensionsInFlow(flow: Flow, directory: Directory): string[] {
  const numbers = new Set<string>();
  for (const node of flow.nodes) {
    const block = node.block;
    if (block.type === "ring_extension") numbers.add(block.extension);
    if (block.type === "ring_group" || block.type === "extension_status") for (const number of block.extensions) numbers.add(number);
    if (block.type === "queue") {
      const queue = directory.queues.find((candidate) => candidate.id === block.queue);
      for (const member of queue?.members ?? []) if (member.extension) numbers.add(member.extension);
    }
  }
  numbers.delete("");
  return [...numbers].sort();
}

/** `1@2s, 0@4.5s` or plain `1 0` (one key per second after the prompt starts). */
export function parseKeys(text: string): { at_ms: number; key: string }[] {
  const keys: { at_ms: number; key: string }[] = [];
  let fallback = 1000;
  for (const part of text.split(/[,\s]+/).filter(Boolean)) {
    const [key, at] = part.split("@");
    const digit = (key ?? "").trim();
    if (!/^[0-9*#]$/.test(digit)) continue;
    const seconds = at ? Number.parseFloat(at) : NaN;
    keys.push({ key: digit, at_ms: Number.isFinite(seconds) ? Math.round(seconds * 1000) : fallback });
    fallback = (keys[keys.length - 1]?.at_ms ?? fallback) + 1000;
  }
  return keys.sort((left, right) => left.at_ms - right.at_ms);
}

export function SimulationPanel({
  flow,
  flowId,
  directory,
  result,
  onResult,
  onSelectNode,
  onClose,
}: {
  flow: Flow;
  flowId: string;
  directory: Directory;
  result: Simulation | null;
  onResult: (simulation: Simulation | null) => void;
  onSelectNode: (id: string) => void;
  onClose: () => void;
}) {
  const [scenario, setScenario] = useState<Scenario>(() => restore(flowId) ?? blankScenario(flow));
  const [running, setRunning] = useState(false);
  const [open, setOpen] = useState(false);

  useEffect(() => {
    window.localStorage.setItem(`siphon-pbx:scenario:${flowId}`, JSON.stringify(scenario));
  }, [flowId, scenario]);

  const extensions = useMemo(() => extensionsInFlow(flow, directory), [flow, directory]);
  const numbers = useMemo(
    () => flow.nodes.flatMap((node) => (node.block.type === "inbound" ? dialledNumbers(node.block) : [])),
    [flow],
  );

  const run = async () => {
    setRunning(true);
    try {
      const phones: Record<string, Phone> = {};
      for (const number of extensions) {
        phones[number] = scenario.phones[number] ?? { state: "available", answer_after_ms: 4000 };
      }
      const simulation = await api.simulate({
        flow,
        local_time: `${scenario.local_time}:00`.slice(0, 19),
        caller_number: scenario.caller_number,
        dialled_number: scenario.dialled_number || undefined,
        keys: parseKeys(scenario.keys),
        phones,
        caller_hangs_up_at_ms: scenario.hang_up_after ? scenario.hang_up_after * 1000 : null,
      });
      onResult(simulation);
    } catch (error) {
      onResult(null);
      toastError(error);
    } finally {
      setRunning(false);
    }
  };

  const setPhone = (number: string, patch: Partial<Phone>) => {
    const current = scenario.phones[number] ?? { state: "available" as PhoneState, answer_after_ms: 4000 };
    setScenario({ ...scenario, phones: { ...scenario.phones, [number]: { ...current, ...patch } } });
  };

  return (
    <section className="simulation">
      <div className="simulation-bar">
        <span style={{ fontWeight: 600, marginRight: 4 }}>Simulation</span>
        <input
          className="input mono"
          style={{ width: 132 }}
          value={scenario.caller_number}
          aria-label="Caller number"
          onChange={(event) => setScenario({ ...scenario, caller_number: event.target.value })}
        />
        <input
          className="input mono"
          style={{ width: 186 }}
          type="datetime-local"
          value={scenario.local_time}
          aria-label="When the call arrives"
          onChange={(event) => setScenario({ ...scenario, local_time: event.target.value })}
        />
        {numbers.length > 1 ? (
          <select
            className="select mono"
            style={{ width: 150 }}
            value={scenario.dialled_number}
            aria-label="Dialled number"
            onChange={(event) => setScenario({ ...scenario, dialled_number: event.target.value })}
          >
            {numbers.map((number) => (
              <option key={number} value={number}>
                {number}
              </option>
            ))}
          </select>
        ) : null}
        <input
          className="input mono"
          style={{ width: 120 }}
          placeholder="presses 1, 0"
          value={scenario.keys}
          aria-label="Keys pressed"
          onChange={(event) => setScenario({ ...scenario, keys: event.target.value })}
        />
        <button className={open ? "btn small active" : "btn small"} type="button" onClick={() => setOpen(!open)}>
          Phones
          <span className="faint mono">{extensions.length}</span>
        </button>
        <button className="btn small primary" type="button" onClick={() => void run()} disabled={running}>
          <Icon name="play" size={12} />
          {running ? "Running…" : "Run"}
        </button>
        {result ? <Outcome simulation={result} /> : null}
        <button className="ghost" type="button" style={{ marginLeft: "auto" }} aria-label="Close the simulation panel" onClick={onClose}>
          <Icon name="close" size={14} />
        </button>
      </div>

      {open ? (
        <div className="phones">
          {extensions.length === 0 ? <span className="hint">This flow rings nobody yet.</span> : null}
          {extensions.map((number) => {
            const phone = scenario.phones[number] ?? { state: "available" as PhoneState, answer_after_ms: 4000 };
            const extension = directory.extensions.find((candidate) => candidate.number === number);
            return (
              <div key={number} className="phone-row">
                <span className="mono">{number}</span>
                <span className="muted phone-name">{extension?.name ?? "unknown"}</span>
                <div className="seg">
                  {PHONE_STATES.map((state) => (
                    <button
                      key={state.value}
                      type="button"
                      className={phone.state === state.value ? "on" : ""}
                      onClick={() => setPhone(number, { state: state.value })}
                    >
                      {state.label}
                    </button>
                  ))}
                </div>
                <label className="row" style={{ gap: 6, fontSize: 12 }}>
                  <span className="faint">answers after</span>
                  <input
                    className="input mono"
                    style={{ width: 64 }}
                    type="number"
                    min={0}
                    max={600}
                    disabled={phone.state !== "available"}
                    value={phone.answer_after_ms === null ? "" : Math.round(phone.answer_after_ms / 1000)}
                    placeholder="never"
                    onChange={(event) =>
                      setPhone(number, {
                        answer_after_ms: event.target.value === "" ? null : Number(event.target.value) * 1000,
                      })
                    }
                  />
                  <span className="faint">s</span>
                </label>
              </div>
            );
          })}
          <label className="row" style={{ gap: 6, fontSize: 12 }}>
            <span className="faint">caller gives up after</span>
            <input
              className="input mono"
              style={{ width: 70 }}
              type="number"
              min={1}
              placeholder="never"
              value={scenario.hang_up_after ?? ""}
              onChange={(event) => setScenario({ ...scenario, hang_up_after: event.target.value === "" ? null : Number(event.target.value) })}
            />
            <span className="faint">s</span>
          </label>
        </div>
      ) : null}

      {result ? <Steps simulation={result} directory={directory} flow={flow} flowId={flowId} onSelectNode={onSelectNode} /> : <div className="simulation-empty">Run the call to see the path it takes.</div>}
    </section>
  );
}

function Outcome({ simulation }: { simulation: Simulation }) {
  const outcome = simulation.outcome;
  let text: string;
  switch (outcome.outcome) {
    case "answered":
      text = `Answered by ${outcome.by} at ${offset(simulation.duration_ms)}`;
      break;
    case "answered_by_bot":
      text = `Answered by a voice bot agent at ${offset(simulation.duration_ms)}`;
      break;
    case "voicemail_left":
      text = `Message left, ${duration(outcome.duration_ms)}`;
      break;
    case "no_message_left":
      text = `Reached voicemail and left no message at ${offset(simulation.duration_ms)}`;
      break;
    case "hung_up":
      text = `Flow hung up at ${offset(simulation.duration_ms)}`;
      break;
    case "caller_hung_up":
      text = `Caller hung up at ${offset(simulation.duration_ms)}`;
      break;
    case "rejected":
      text = `Refused as ${REJECT_CAUSE_LABELS[outcome.cause].toLowerCase()} at ${offset(simulation.duration_ms)}`;
      break;
    case "anonymous_rejected":
      text = `Refused 433: extension ${outcome.extension} rejects anonymous callers, at ${offset(simulation.duration_ms)}`;
      break;
    case "dialled_out":
      text = `Placed out to ${outcome.number} at ${offset(simulation.duration_ms)}`;
      break;
    case "flow_error":
      text = outcome.message;
      break;
    case "transferred":
      text = `Transferred to ${outcome.to} (${outcome.mode}) at ${offset(simulation.duration_ms)}`;
      break;
  }
  return <span className={`pill ${outcomeView(outcome).tone}`}>{text}</span>;
}

interface StepView {
  node: string;
  title: string;
  kind: string;
  family: string;
  icon: ReturnType<typeof blockInfo>["icon"];
  detail: string;
  at: number;
  until: number | null;
}

/**
 * The trace as steps: one per block the call entered, with why it left.
 *
 * `own` says which flow is on the canvas and what to call another. A call handed to another flow carries on
 * there, and its blocks are not this flow's: the block that handed it over says where it went, and the
 * blocks after that are left out rather than looked up here by an id that only means something over there.
 */
export function steps(
  simulation: Simulation,
  title: (node: string) => { title: string; kind: string; family: string; icon: StepView["icon"] },
  own?: { flow: string; nameOf: (flow: string) => string },
): StepView[] {
  const list: StepView[] = [];
  let here = true;
  for (const entry of simulation.trace as TraceEntry[]) {
    if (entry.step === "entered_flow") {
      const last = list[list.length - 1];
      if (own && here && entry.flow !== own.flow && last) last.detail = `continued in ${own.nameOf(entry.flow)}`;
      here = !own || entry.flow === own.flow;
    } else if (!here && entry.step !== "finished") {
      continue;
    } else if (entry.step === "entered" && entry.node) {
      const named = title(entry.node);
      list.push({ node: entry.node, ...named, detail: "", at: entry.offset_ms, until: null });
    } else if (entry.step === "left") {
      const last = list[list.length - 1];
      if (last) {
        last.detail = entry.reason;
        last.until = entry.offset_ms;
      }
    } else if (entry.step === "connected") {
      const last = list[list.length - 1];
      if (last && !last.detail) last.detail = `answered by ${entry.extension}`;
    } else if (entry.step === "connected_to_bot") {
      const last = list[list.length - 1];
      if (last && !last.detail) last.detail = "answered by a voice bot agent";
    } else if (entry.step === "finished") {
      const last = list[list.length - 1];
      if (last && last.until === null) last.until = entry.offset_ms;
    }
  }
  return list;
}

function Steps({
  simulation,
  directory,
  flow,
  flowId,
  onSelectNode,
}: {
  simulation: Simulation;
  directory: Directory;
  flow: Flow;
  flowId: string;
  onSelectNode: (id: string) => void;
}) {
  const named = (id: string) => {
    const node = flow.nodes.find((candidate) => candidate.id === id);
    if (!node) return { title: id, kind: "", family: "end", icon: "hangup" as const };
    const info = blockInfo(node.block.type);
    return {
      title: node.label?.trim() || blockTitle(node.block, directory),
      kind: info.name,
      family: info.family,
      icon: info.icon,
    };
  };
  const list = steps(simulation, named, { flow: flowId, nameOf: (target) => flowLabel(directory.flows, target) });
  const total = Math.max(simulation.duration_ms, 1);

  return (
    <div className="steps-wrap">
      <ol className="steps-track">
        {list.map((step, index) => (
          <li key={`${step.node}-${index}`}>
            <button type="button" className="step" onClick={() => onSelectNode(step.node)}>
              <span className={`tile t-${step.family}`}>
                <Icon name={step.icon} size={14} />
              </span>
              <span className="step-title">{step.title}</span>
              <span className="step-detail">{step.detail || step.kind}</span>
              <span className="mono faint step-time">
                {offset(step.at)}
                {step.until !== null && step.until > step.at ? ` – ${offset(step.until)}` : ""}
              </span>
            </button>
          </li>
        ))}
      </ol>
      <div className="timeline" aria-hidden="true">
        {list.map((step, index) => {
          const end = step.until ?? simulation.duration_ms;
          const width = Math.max(0.8, ((end - step.at) / total) * 100);
          return <span key={index} className={`timeline-part family-${step.family}`} style={{ width: `${width}%` }} title={`${step.title} · ${duration(end - step.at)}`} />;
        })}
      </div>
    </div>
  );
}

function restore(flowId: string): Scenario | null {
  try {
    const stored = window.localStorage.getItem(`siphon-pbx:scenario:${flowId}`);
    return stored ? (JSON.parse(stored) as Scenario) : null;
  } catch {
    return null;
  }
}
