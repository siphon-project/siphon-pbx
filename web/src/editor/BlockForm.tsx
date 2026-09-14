// The inspector's form for the selected block. Every field writes straight into the flow document.

import { Field, NumberInput, SwitchRow } from "../components/Fields";
import { Icon } from "../components/Icon";
import type { Directory } from "../directory";
import { blockInfo, CALL_VARIABLES } from "../flow/catalogue";
import type { Block, Flow, FlowNode, IvrOption, MatchCase, Matcher } from "../flow/model";
import { portId, variablesIn } from "../flow/model";
import { Link } from "../router";

const DIGITS = ["0", "1", "2", "3", "4", "5", "6", "7", "8", "9", "*", "#"];

/** The variables the flow sets, for the variable pickers. */
interface FlowVariables {
  /** Set by any set variable block in the flow. */
  inFlow: string[];
  /** Set by a set variable block other than the one being edited. */
  elsewhere: string[];
}

export function BlockForm({
  node,
  flow,
  directory,
  onChange,
}: {
  node: FlowNode;
  flow: Flow;
  directory: Directory;
  onChange: (node: FlowNode) => void;
}) {
  const info = blockInfo(node.block.type);
  const setBlock = (block: Block) => onChange({ ...node, block });
  const variables: FlowVariables = {
    inFlow: variablesIn(flow),
    elsewhere: variablesIn({ ...flow, nodes: flow.nodes.filter((other) => other.id !== node.id) }),
  };

  return (
    <div className="stack">
      <div className="row" style={{ gap: 10 }}>
        <span className={`tile large t-${info.family}`}>
          <Icon name={info.icon} size={18} />
        </span>
        <span className="stack-tight" style={{ gap: 0 }}>
          <span style={{ fontSize: 15, fontWeight: 600 }}>{info.name}</span>
          <span className="faint" style={{ fontSize: 12 }}>
            {info.description}
          </span>
        </span>
      </div>

      <Field label="Name on the canvas" hint="Optional. Without one the block shows what it points at.">
        <input
          className="input"
          value={node.label ?? ""}
          placeholder={info.name}
          onChange={(event) => onChange({ ...node, label: event.target.value || undefined })}
        />
      </Field>

      <Settings block={node.block} directory={directory} variables={variables} onChange={setBlock} />
    </div>
  );
}

function Missing({ what, to }: { what: string; to: string }) {
  return (
    <span className="hint">
      No {what} yet. <Link to={to}>Make one</Link> and it appears here.
    </span>
  );
}

function Settings({
  block,
  directory,
  variables,
  onChange,
}: {
  block: Block;
  directory: Directory;
  variables: FlowVariables;
  onChange: (block: Block) => void;
}) {
  switch (block.type) {
    case "inbound":
      return (
        <Field label="Numbers" hint="One per line, as callers dial them. A number leads to one flow.">
          <textarea
            className="textarea mono"
            rows={3}
            value={block.numbers.join("\n")}
            placeholder="+15550100"
            onChange={(event) =>
              onChange({
                ...block,
                numbers: event.target.value
                  .split("\n")
                  .map((number) => number.trim())
                  .filter(Boolean),
              })
            }
          />
        </Field>
      );

    case "time_schedule":
      return (
        <Field label="Schedule" hint="Its hours and holidays decide which port the call leaves by.">
          {directory.schedules.length ? (
            <select className="select" value={block.schedule} onChange={(event) => onChange({ ...block, schedule: event.target.value })}>
              <option value="">Choose a schedule…</option>
              {directory.schedules.map((schedule) => (
                <option key={schedule.id} value={schedule.id}>
                  {schedule.name}
                </option>
              ))}
            </select>
          ) : (
            <Missing what="schedules" to="/schedules" />
          )}
        </Field>
      );

    case "override":
      return (
        <Field label="Override" hint="While it is on, calls take the override port.">
          {directory.toggles.length ? (
            <select className="select" value={block.toggle} onChange={(event) => onChange({ ...block, toggle: event.target.value })}>
              <option value="">Choose an override…</option>
              {directory.toggles.map((toggle) => (
                <option key={toggle.id} value={toggle.id}>
                  {toggle.name} {toggle.on ? "(on)" : ""}
                </option>
              ))}
            </select>
          ) : (
            <Missing what="overrides" to="/overrides" />
          )}
        </Field>
      );

    case "set_variable":
      return (
        <>
          <Field label="Variable" hint="Your own name; caller. and dialled. are the call's own.">
            <input className="input mono" value={block.name} placeholder="language" onChange={(event) => onChange({ ...block, name: event.target.value })} />
          </Field>
          <Field label="Value">
            <div className="seg" style={{ marginBottom: 8 }}>
              <button
                type="button"
                className={block.value.from === "static" ? "on" : ""}
                onClick={() => onChange({ ...block, value: { from: "static", value: "" } })}
              >
                A fixed value
              </button>
              <button
                type="button"
                className={block.value.from === "variable" ? "on" : ""}
                onClick={() => onChange({ ...block, value: { from: "variable", name: "caller.number" } })}
              >
                System variable
              </button>
            </div>
            {block.value.from === "static" ? (
              <input
                className="input mono"
                value={block.value.value}
                onChange={(event) => onChange({ ...block, value: { from: "static", value: event.target.value } })}
              />
            ) : (
              <VariableSelect
                value={block.value.name}
                groups={[SYSTEM_VARIABLES, setInFlow("Set earlier in this flow", variables.elsewhere)]}
                onChange={(name) => onChange({ ...block, value: { from: "variable", name } })}
              />
            )}
          </Field>
        </>
      );

    case "match_variable": {
      const setCase = (index: number, update: MatchCase) =>
        onChange({ ...block, cases: block.cases.map((candidate, other) => (other === index ? update : candidate)) });
      return (
        <>
          <Field label="Variable">
            <VariableSelect
              value={block.name}
              groups={[setInFlow("Set in this flow", variables.inFlow), SYSTEM_VARIABLES]}
              onChange={(name) => onChange({ ...block, name })}
            />
          </Field>
          <div className="stack-tight">
            <span className="section-title">Cases</span>
            <span className="hint">Tried in order; the first that matches wins, otherwise the call takes “no match”.</span>
            {block.cases.map((entry, index) => (
              <div key={index} className="match-case">
                <div className="case-row">
                  <select
                    className="select"
                    style={{ width: 106 }}
                    value={entry.matcher.kind}
                    aria-label="How it matches"
                    onChange={(event) => setCase(index, { ...entry, matcher: emptyMatcher(event.target.value as Matcher["kind"]) })}
                  >
                    <option value="equals">is</option>
                    <option value="starts_with">starts with</option>
                    <option value="one_of">is one of</option>
                  </select>
                  <input
                    className="input mono"
                    value={matcherText(entry.matcher)}
                    aria-label="Value"
                    onChange={(event) => setCase(index, { ...entry, matcher: withText(entry.matcher, event.target.value) })}
                  />
                  <button
                    className="ghost"
                    type="button"
                    aria-label="Remove case"
                    onClick={() => onChange({ ...block, cases: block.cases.filter((_, other) => other !== index) })}
                  >
                    <Icon name="trash" size={14} />
                  </button>
                </div>
                <Field label="Leaves by port" hint="The name this case's port shows on the canvas.">
                  <input
                    className="input"
                    value={entry.port}
                    onChange={(event) => setCase(index, { ...entry, port: portId(event.target.value) })}
                  />
                </Field>
              </div>
            ))}
            <button
              className="btn small"
              type="button"
              onClick={() =>
                onChange({
                  ...block,
                  cases: [...block.cases, { port: `case_${block.cases.length + 1}`, matcher: { kind: "equals", value: "" } }],
                })
              }
            >
              <Icon name="plus" size={13} strokeWidth={1.8} />
              Add case
            </button>
          </div>
        </>
      );
    }

    case "extension_status":
      return (
        <>
          <ExtensionPicker
            label="Extensions"
            hint="How many of these are free decides the port."
            directory={directory}
            chosen={block.extensions}
            onChange={(extensions) => onChange({ ...block, extensions })}
          />
          <Field label="“Some available” from" hint="At least this share free, but not all of them.">
            <NumberInput
              value={block.threshold_percent}
              min={1}
              max={99}
              suffix="%"
              onChange={(value) => onChange({ ...block, threshold_percent: Math.max(1, Math.min(99, value ?? 50)) })}
            />
          </Field>
        </>
      );

    case "announcement":
      return (
        <Field label="Prompt" hint="Played once, then the call carries on.">
          <PromptSelect directory={directory} value={block.prompt} onChange={(prompt) => onChange({ ...block, prompt })} />
        </Field>
      );

    case "ivr_menu": {
      const setOption = (index: number, option: IvrOption) =>
        onChange({ ...block, options: block.options.map((candidate, other) => (other === index ? option : candidate)) });
      return (
        <>
          <Field label="Menu prompt" hint="Keys pressed during it are heard, so the caller can press through it.">
            <PromptSelect directory={directory} value={block.prompt} onChange={(prompt) => onChange({ ...block, prompt })} />
          </Field>
          <div className="grid-2">
            <Field label="Play it at most">
              <NumberInput value={block.attempts} min={1} max={10} suffix="×" onChange={(value) => onChange({ ...block, attempts: value ?? 1 })} />
            </Field>
            <Field label="Wait for a key">
              <NumberInput
                value={Math.round(block.response_timeout_ms / 1000)}
                min={1}
                max={60}
                suffix="s"
                onChange={(value) => onChange({ ...block, response_timeout_ms: (value ?? 5) * 1000 })}
              />
            </Field>
          </div>
          <Field label="Wait between keys" hint="For options of more than one key.">
            <NumberInput
              value={Math.round(block.digit_timeout_ms / 1000)}
              min={1}
              max={60}
              suffix="s"
              onChange={(value) => onChange({ ...block, digit_timeout_ms: (value ?? 3) * 1000 })}
            />
          </Field>
          <Field label="After a wrong key" hint="Played before the menu repeats.">
            <PromptSelect
              directory={directory}
              value={block.invalid_prompt ?? ""}
              allowNone="Nothing, repeat the menu"
              onChange={(prompt) => onChange({ ...block, invalid_prompt: prompt || null })}
            />
          </Field>
          <div className="stack-tight">
            <span className="section-title">Options</span>
            {block.options.map((option, index) => (
              <div key={index} className="case-row">
                <input
                  className="input mono"
                  style={{ width: 70 }}
                  value={option.digits}
                  aria-label="Keys"
                  onChange={(event) => setOption(index, { ...option, digits: event.target.value.replace(/[^0-9*#]/g, "") })}
                />
                <input
                  className="input"
                  value={option.port}
                  aria-label="Port name"
                  onChange={(event) => setOption(index, { ...option, port: portId(event.target.value) })}
                />
                <button
                  className="ghost"
                  type="button"
                  aria-label="Remove option"
                  onClick={() => onChange({ ...block, options: block.options.filter((_, other) => other !== index) })}
                >
                  <Icon name="trash" size={14} />
                </button>
              </div>
            ))}
            <button
              className="btn small"
              type="button"
              onClick={() =>
                onChange({
                  ...block,
                  options: [
                    ...block.options,
                    { digits: String(block.options.length + 1), port: `option_${block.options.length + 1}` },
                  ],
                })
              }
            >
              <Icon name="plus" size={13} strokeWidth={1.8} />
              Add option
            </button>
          </div>
        </>
      );
    }

    case "ring_extension":
      return (
        <>
          <Field label="Extension">
            {directory.extensions.length ? (
              <select className="select" value={block.extension} onChange={(event) => onChange({ ...block, extension: event.target.value })}>
                <option value="">Choose an extension…</option>
                {directory.extensions.map((extension) => (
                  <option key={extension.number} value={extension.number}>
                    {extension.number} · {extension.name}
                  </option>
                ))}
              </select>
            ) : (
              <Missing what="extensions" to="/extensions" />
            )}
          </Field>
          <Field label="Ring for">
            <NumberInput value={block.timeout_secs} min={1} max={600} suffix="s" onChange={(value) => onChange({ ...block, timeout_secs: value ?? 20 })} />
          </Field>
        </>
      );

    case "ring_group":
      return (
        <>
          <ExtensionPicker
            label="Extensions"
            directory={directory}
            chosen={block.extensions}
            onChange={(extensions) => onChange({ ...block, extensions })}
          />
          <Field label="How they ring">
            <div className="seg">
              <button type="button" className={block.strategy === "all" ? "on" : ""} onClick={() => onChange({ ...block, strategy: "all" })}>
                All at once
              </button>
              <button type="button" className={block.strategy === "sequential" ? "on" : ""} onClick={() => onChange({ ...block, strategy: "sequential" })}>
                One after another
              </button>
            </div>
          </Field>
          <Field label={block.strategy === "all" ? "Ring for" : "Ring each for"}>
            <NumberInput value={block.timeout_secs} min={1} max={600} suffix="s" onChange={(value) => onChange({ ...block, timeout_secs: value ?? 20 })} />
          </Field>
        </>
      );

    case "queue":
      return (
        <>
          <Field label="Queue" hint="Its agents, strategy and hold music are set on the Queues page.">
            {directory.queues.length ? (
              <select className="select" value={block.queue} onChange={(event) => onChange({ ...block, queue: event.target.value })}>
                <option value="">Choose a queue…</option>
                {directory.queues.map((queue) => (
                  <option key={queue.id} value={queue.id}>
                    {queue.name}
                  </option>
                ))}
              </select>
            ) : (
              <Missing what="queues" to="/queues" />
            )}
          </Field>
          <Field label="Key to leave the queue" hint="Gives the block a breakout port, for “press 0 for voicemail”.">
            <select
              className="select"
              value={block.breakout_key ?? ""}
              onChange={(event) => onChange({ ...block, breakout_key: event.target.value || null })}
            >
              <option value="">No breakout key</option>
              {DIGITS.map((digit) => (
                <option key={digit} value={digit}>
                  {digit}
                </option>
              ))}
            </select>
          </Field>
        </>
      );

    case "voicemail":
      return (
        <Field label="Mailbox" hint="The caller hears its greeting, a beep, then records until they hang up or press #.">
          {directory.mailboxes.length ? (
            <select className="select" value={block.mailbox} onChange={(event) => onChange({ ...block, mailbox: event.target.value })}>
              <option value="">Choose a mailbox…</option>
              {directory.mailboxes.map((mailbox) => (
                <option key={mailbox.id} value={mailbox.id}>
                  {mailbox.name}
                </option>
              ))}
            </select>
          ) : (
            <Missing what="mailboxes" to="/voicemail" />
          )}
        </Field>
      );

    case "hang_up":
      return <span className="hint">The call ends here. Nothing to set.</span>;
  }
}

/** One group of a variable picker. */
interface VariableGroup {
  label: string;
  variables: { name: string; description?: string }[];
}

const SYSTEM_VARIABLES: VariableGroup = { label: "System", variables: CALL_VARIABLES };

/** Names the flow sets, as a group of a picker. A name of the call's own is listed under System only. */
function setInFlow(label: string, names: string[]): VariableGroup {
  return {
    label,
    variables: names
      .filter((name) => !CALL_VARIABLES.some((variable) => variable.name === name))
      .map((name) => ({ name })),
  };
}

/**
 * A variable picked from lists. A stored name that is in none of them stays chosen, marked as not
 * known, so opening a block never changes the variable it reads.
 */
function VariableSelect({
  value,
  groups,
  onChange,
}: {
  value: string;
  groups: VariableGroup[];
  onChange: (name: string) => void;
}) {
  const known = value === "" || groups.some((group) => group.variables.some((variable) => variable.name === value));
  return (
    <select className="select" value={value} onChange={(event) => onChange(event.target.value)}>
      <option value="">Choose a variable…</option>
      {known ? null : <option value={value}>{`${value} · not known`}</option>}
      {groups.map((group) =>
        group.variables.length ? (
          <optgroup key={group.label} label={group.label}>
            {group.variables.map((variable) => (
              <option key={variable.name} value={variable.name}>
                {variable.description ? `${variable.name} · ${variable.description}` : variable.name}
              </option>
            ))}
          </optgroup>
        ) : null,
      )}
    </select>
  );
}

function PromptSelect({
  directory,
  value,
  onChange,
  allowNone,
}: {
  directory: Directory;
  value: string;
  onChange: (id: string) => void;
  allowNone?: string;
}) {
  if (!directory.prompts.length) return <Missing what="prompts" to="/prompts" />;
  return (
    <select className="select" value={value} onChange={(event) => onChange(event.target.value)}>
      <option value="">{allowNone ?? "Choose a prompt…"}</option>
      {directory.prompts.map((prompt) => (
        <option key={prompt.id} value={prompt.id}>
          {prompt.name}
        </option>
      ))}
    </select>
  );
}

function ExtensionPicker({
  label,
  hint,
  directory,
  chosen,
  onChange,
}: {
  label: string;
  hint?: string;
  directory: Directory;
  chosen: string[];
  onChange: (extensions: string[]) => void;
}) {
  if (!directory.extensions.length) {
    return (
      <Field label={label}>
        <Missing what="extensions" to="/extensions" />
      </Field>
    );
  }
  return (
    <div className="field">
      <span className="label">{label}</span>
      <div className="picker">
        {directory.extensions.map((extension) => (
          <label key={extension.number} className="picker-row">
            <input
              type="checkbox"
              checked={chosen.includes(extension.number)}
              onChange={(event) =>
                onChange(
                  event.target.checked
                    ? [...chosen, extension.number]
                    : chosen.filter((number) => number !== extension.number),
                )
              }
            />
            <span className="mono">{extension.number}</span>
            <span className="muted" style={{ overflow: "hidden", textOverflow: "ellipsis", whiteSpace: "nowrap" }}>
              {extension.name}
            </span>
          </label>
        ))}
      </div>
      {hint ? <span className="hint">{hint}</span> : null}
    </div>
  );
}

function emptyMatcher(kind: Matcher["kind"]): Matcher {
  switch (kind) {
    case "equals":
      return { kind, value: "" };
    case "starts_with":
      return { kind, prefix: "" };
    case "one_of":
      return { kind, values: [] };
  }
}

function matcherText(matcher: Matcher): string {
  switch (matcher.kind) {
    case "equals":
      return matcher.value;
    case "starts_with":
      return matcher.prefix;
    case "one_of":
      return matcher.values.join(", ");
  }
}

function withText(matcher: Matcher, text: string): Matcher {
  switch (matcher.kind) {
    case "equals":
      return { kind: "equals", value: text };
    case "starts_with":
      return { kind: "starts_with", prefix: text };
    case "one_of":
      return {
        kind: "one_of",
        values: text
          .split(",")
          .map((value) => value.trim())
          .filter(Boolean),
      };
  }
}

export { SwitchRow };
