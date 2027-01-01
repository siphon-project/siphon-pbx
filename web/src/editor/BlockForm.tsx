// The inspector's form for the selected block. Every field writes straight into the flow document,
// except an override's own name and state, which are saved to the override at once.

import { useId, useState } from "react";
import { appUrl } from "../base";
import { api } from "../api/client";
import type {
  AnnouncementEndpoint,
  FlowDirection,
  FlowSummary,
  ProvidedAnnouncementEndpoint,
  Toggle,
  VoiceBot,
} from "../api/types";
import { Field, NumberInput, Switch, SwitchRow } from "../components/Fields";
import { Icon } from "../components/Icon";
import { OverrideState, stateName } from "../components/OverrideState";
import { OwnNumberSelect } from "../components/OwnNumberSelect";
import { unownedBlocks, unownedClaims, useOwnedEntries } from "../ownNumbers";
import { toastError } from "../components/Toasts";
import { type Directory, refresh, useDirectory } from "../directory";
import { blockInfo, CALL_VARIABLES } from "../flow/catalogue";
import { LISTEN_SAMPLE_RATES } from "../flow/model";
import type { Block, BotPool, CalleeLanguage, CallerId, CallHandlingChange, DivertReason, Flow, FlowNode, IvrOption, MatchCase, Matcher, NumberForm, NumberRange, RejectCause, SpokenOption } from "../flow/model";
import {
  CALLER_ID_LABELS,
  DIVERT_CALLER_IDS,
  DIVERT_REASON_LABELS,
  DIVERT_REASONS,
  freeDigits,
  freePortId,
  isOwnMailbox,
  MAILBOX_OWNER_LABELS,
  NUMBER_FORM_LABELS,
  portId,
  PREPARED_NUMBER,
  REJECT_CAUSE_LABELS,
  REJECT_CAUSES,
  RINGING_EXTENSION,
  variablesIn,
} from "../flow/model";
import { flipOverride, makeOverride } from "../overrides";
import { describeSubset, withSubset } from "../transferDestinations";
import { directionOfEdited, flowChoices, flowTarget } from "../goToFlow";
import { Link } from "../router";
import { offers } from "../nav";
import { holds, missing, useAccess } from "../sections";
import {
  MAX_POOL_CONCURRENT,
  MAX_POOL_MEMBERS,
  MAX_POOL_WEIGHT,
  MIN_POOL_MEMBERS,
  poolProblems,
  sharePercent,
  startPool,
  withAddedMember,
  withMember,
  withoutMember,
} from "../flow/pool";
import { OPERATOR_VOICE_BOT, noBotNamedLabel, operatorBotLabel } from "../voiceBot";
import { providedEndpointLabel } from "../announcementEndpoint";
import { type OpenedResource, type ResourceField, resourceKind, sectionOf } from "./drawer";
import { ResourceDrawer } from "./ResourceDrawer";
import { calleeWithKind, sameLanguageProblem, translateLanguageProblem, translateLanguageValue } from "./translateStep";

const DIGITS = ["0", "1", "2", "3", "4", "5", "6", "7", "8", "9", "*", "#"];

/**
 * The option standing for the ringing extension's own mailbox. A mailbox id is a UUID, so this
 * cannot collide with one.
 */
const OWN_MAILBOX = "own:ringing_extension";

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
  onPick,
  flowId,
  onOpenFlow,
}: {
  node: FlowNode;
  flow: Flow;
  directory: Directory;
  /** Which of the organisation's flows `flow` is, so a go to flow block is not offered the flow it is in. */
  flowId?: string;
  /** Opens another flow in the designer, after saving this one. Without it the block offers no way there. */
  onOpenFlow?: (flow: string) => void;
  onChange: (node: FlowNode) => void;
  /** Names what the drawer made in this block. It arrives after an await, so it is applied to the flow as it is by then. */
  onPick: (field: ResourceField, id: string) => void;
}) {
  const info = blockInfo(node.block.type);
  const setBlock = (block: Block) => onChange({ ...node, block });
  const variables: FlowVariables = {
    inFlow: variablesIn(flow),
    elsewhere: variablesIn({ ...flow, nodes: flow.nodes.filter((other) => other.id !== node.id) }),
  };
  // The schedule, queue or prompt open in the drawer over the inspector.
  const [opened, setOpened] = useState<OpenedResource | null>(null);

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

      <Settings
        block={node.block}
        directory={directory}
        editing={flow}
        flowId={flowId}
        onOpenFlow={onOpenFlow}
        variables={variables}
        onChange={setBlock}
        onOpen={(field, id) => setOpened({ field, id })}
      />

      {opened ? (
        <ResourceDrawer
          key={`${opened.field}:${opened.id ?? "new"}`}
          opened={opened}
          directory={directory}
          onCreated={(id) => onPick(opened.field, id)}
          onClose={() => setOpened(null)}
        />
      ) : null}
    </div>
  );
}

function Missing({ what, to }: { what: string; to: string }) {
  // A page this user is not offered would only send them back: say who can make one instead.
  const offered = offers(useAccess(), to);
  return (
    <span className="hint">
      No {what} yet. {offered ? <Link to={to}>Make one</Link> : "Ask an administrator to make one"} and it appears here.
    </span>
  );
}

/**
 * Which of the organisation's bots a voice block hands the caller to.
 *
 * The names are offered and the id is stored, so renaming a bot leaves this block pointing at the same one.
 *
 * Two states this has to show honestly rather than tidy away:
 *   * **no bot named.** A version drawn before a flow could say which has none, and so does a block just
 *     added. It goes to the organisation's bot while there is exactly one to mean, and to nothing once
 *     there are several — so the option says which of those it is instead of reading like a default. The
 *     picker never fills it in on its own: a bot chosen for the author is a bot they never read.
 *   * **a bot the organisation no longer has.** It stays chosen rather than being quietly repointed at
 *     another, and its id is the option's value but never its text: a UUID on screen tells nobody
 *     anything. The validator raises the error; this is so the picker does not contradict it.
 */
function VoiceBotPicker({
  bots,
  provided,
  value,
  onChange,
  label = "Voice bot",
  hint = "The bot this block hands the caller to. It is stored as the bot itself rather than its name, so renaming one on the Voice bots page leaves every flow that names it running unchanged.",
}: {
  label?: string;
  hint?: string;
  bots: VoiceBot[];
  /** The bot the operator provides, by name, or null. An option of its own (the reserved `operator` value)
   *  whenever there is one, so a block can name it beside the organisation's own bots; with none provided
   *  the option is not offered. */
  provided: string | null;
  value: string | null;
  onChange: (bot: string | null) => void;
}) {
  const select = useId();
  const known =
    value === null ||
    bots.some((bot) => bot.id === value) ||
    (value === OPERATOR_VOICE_BOT && provided !== null);
  return (
    <div className="field">
      <label className="label" htmlFor={select}>
        {label}
      </label>
      {bots.length || provided !== null || !known ? (
        <select
          id={select}
          className="select"
          value={value ?? ""}
          onChange={(event) => onChange(event.target.value === "" ? null : event.target.value)}
        >
          <option value="">{noBotNamedLabel(bots.length, provided)}</option>
          {bots.map((bot) => (
            <option key={bot.id} value={bot.id}>
              {bot.name}
            </option>
          ))}
          {provided !== null ? (
            <option key={OPERATOR_VOICE_BOT} value={OPERATOR_VOICE_BOT}>
              {operatorBotLabel(provided)}
            </option>
          ) : null}
          {known ? null : (
            <option value={value ?? ""}>
              {value === OPERATOR_VOICE_BOT
                ? "the operator's bot, which the operator no longer provides"
                : "a bot this organisation no longer has"}
            </option>
          )}
        </select>
      ) : null}
      {bots.length || provided !== null ? null : <Missing what="voice bots" to="/voice-bots" />}
      <span className="hint">{hint}</span>
    </div>
  );
}

/** The block with its bot choice replaced. A single bot leaves `pool` off the block altogether, so a block
 *  naming one bot is written exactly as it was before pools existed. */
function withChoice<T extends { bot: string | null; pool?: BotPool }>(block: T, choice: { bot: string | null; pool?: BotPool }): T {
  const { pool: _dropped, ...rest } = block;
  return choice.pool ? { ...rest, bot: null, pool: choice.pool } as T : { ...rest, bot: choice.bot } as T;
}

/**
 * One bot, or several with a rule for spreading the calls between them.
 *
 * The choice between the two is the author's and is shown as one: switching to several keeps the bot the
 * block named as the first row and leaves the second empty (never a bot nobody read), and switching back
 * keeps the first row. Under the percentage rule each row shows its share of the total, because a weight
 * means nothing until it is read against the others; the operator's bot is not offered, because a pool
 * counts each bot's calls and the operator's has no id of its own to count them under.
 */
function VoiceBotChoice({
  directory,
  bot,
  pool,
  onChange,
}: {
  directory: Directory;
  bot: string | null;
  pool: BotPool | undefined;
  onChange: (choice: { bot: string | null; pool?: BotPool }) => void;
}) {
  const provided = directory.providedVoiceBot[0]?.name ?? null;
  const several = pool !== undefined;
  const mode = (
    <Field label="Which bots">
      <div className="seg">
        <button
          type="button"
          className={several ? "" : "on"}
          onClick={() => {
            if (!several) return;
            const first = pool.members[0]?.bot ?? "";
            onChange({ bot: first === "" ? null : first });
          }}
        >
          One bot
        </button>
        <button type="button" className={several ? "on" : ""} onClick={() => several || onChange({ bot: null, pool: startPool(bot) })}>
          Several bots
        </button>
      </div>
    </Field>
  );
  if (!pool) {
    return (
      <>
        <VoiceBotPicker bots={directory.voiceBots} provided={provided} value={bot} onChange={(next) => onChange({ bot: next })} />
        {mode}
      </>
    );
  }
  const shares = sharePercent(pool.members.map((member) => member.weight));
  const problems = poolProblems(pool);
  return (
    <>
      {mode}
      <Field
        label="Spread the calls"
        hint={
          pool.rule === "percentage"
            ? "Each bot gets its weight's share of the day's calls, counted from midnight in the organisation's time zone. The bot furthest below its share takes the next call."
            : "The bot holding the fewest calls right now takes the next one, counted across every flow and node."
        }
      >
        <div className="seg">
          <button type="button" className={pool.rule === "percentage" ? "on" : ""} onClick={() => onChange({ bot: null, pool: { ...pool, rule: "percentage" } })}>
            By percentage
          </button>
          <button type="button" className={pool.rule === "load" ? "on" : ""} onClick={() => onChange({ bot: null, pool: { ...pool, rule: "load" } })}>
            Least busy
          </button>
        </div>
      </Field>
      <div className="field">
        <span className="label">Bots</span>
        <div className="stack-tight" style={{ gap: 6 }}>
          {pool.members.map((member, index) => {
            const taken = pool.members.filter((_, other) => other !== index).map((other) => other.bot);
            return (
              <div className="row" key={index} style={{ gap: 6, alignItems: "center" }}>
                <select
                  className="select"
                  aria-label={`Bot ${index + 1}`}
                  value={member.bot}
                  onChange={(event) => onChange({ bot: null, pool: withMember(pool, index, { ...member, bot: event.target.value }) })}
                >
                  <option value="">Choose a bot</option>
                  {directory.voiceBots.map((candidate) => (
                    <option key={candidate.id} value={candidate.id} disabled={taken.includes(candidate.id)}>
                      {candidate.name}
                    </option>
                  ))}
                  {member.bot !== "" && !directory.voiceBots.some((candidate) => candidate.id === member.bot) ? (
                    <option value={member.bot}>a bot this organisation no longer has</option>
                  ) : null}
                </select>
                {pool.rule === "percentage" ? (
                  <>
                    <span style={{ width: 90 }}>
                      <NumberInput
                        value={member.weight}
                        min={1}
                        max={MAX_POOL_WEIGHT}
                        onChange={(weight) => onChange({ bot: null, pool: withMember(pool, index, { ...member, weight: weight ?? 0 }) })}
                      />
                    </span>
                    <span className="mono faint" style={{ width: 44, textAlign: "right" }} title="Its share of the total weight">
                      {shares[index]}%
                    </span>
                  </>
                ) : null}
                <span style={{ width: 110 }}>
                  <NumberInput
                    value={member.max_concurrent ?? null}
                    min={1}
                    max={MAX_POOL_CONCURRENT}
                    suffix="max"
                    onChange={(maximum) => {
                      const { max_concurrent: _dropped, ...rest } = member;
                      onChange({ bot: null, pool: withMember(pool, index, maximum === null ? rest : { ...rest, max_concurrent: maximum }) });
                    }}
                  />
                </span>
                <button
                  className="btn small"
                  type="button"
                  aria-label={`Remove bot ${index + 1}`}
                  disabled={pool.members.length <= MIN_POOL_MEMBERS}
                  onClick={() => onChange({ bot: null, pool: withoutMember(pool, index) })}
                >
                  Remove
                </button>
              </div>
            );
          })}
        </div>
        <button
          className="btn small"
          type="button"
          style={{ marginTop: 8 }}
          disabled={pool.members.length >= MAX_POOL_MEMBERS}
          onClick={() => onChange({ bot: null, pool: withAddedMember(pool) })}
        >
          Add a bot
        </button>
        {problems.length ? <span className="hint" role="alert">{problems.join("; ")}.</span> : null}
        <span className="hint">
          A bot at its maximum is skipped, and so is one that does not connect: the next is tried, and when none is
          left the call takes the unavailable output. The maximum counts the bot's calls across every flow.
        </span>
        {directory.voiceBots.length === 0 ? <Missing what="voice bots" to="/voice-bots" /> : null}
      </div>
    </>
  );
}

/**
 * Which of the organisation's announcement endpoints a remote announcement block asks for audio.
 *
 * The names are offered and the id is stored, so renaming an endpoint leaves the block pointing at the
 * same one. A block that names none (just added) shows the empty option chosen rather than a preselected
 * endpoint the author never chose, and an endpoint the organisation no longer has stays chosen and says so
 * rather than being quietly repointed.
 */
function EndpointPicker({
  endpoints,
  provided,
  value,
  onChange,
}: {
  endpoints: AnnouncementEndpoint[];
  /** The endpoint the operator provides, or null. Unlike a provided voice bot it is an option of its own: a
   *  block names it by its id, so it is selectable even when the organisation has no endpoint of its own. */
  provided: ProvidedAnnouncementEndpoint | null;
  value: string;
  onChange: (endpoint: string) => void;
}) {
  const select = useId();
  const known =
    value === "" || endpoints.some((endpoint) => endpoint.id === value) || provided?.id === value;
  return (
    <div className="field">
      <label className="label" htmlFor={select}>
        Endpoint
      </label>
      {endpoints.length || provided !== null || !known ? (
        <select id={select} className="select" value={value} onChange={(event) => onChange(event.target.value)}>
          <option value="">Not set — choose an endpoint</option>
          {endpoints.map((endpoint) => (
            <option key={endpoint.id} value={endpoint.id}>
              {endpoint.name}
            </option>
          ))}
          {provided ? (
            <option key={provided.id} value={provided.id}>
              {providedEndpointLabel(provided.name)}
            </option>
          ) : null}
          {known ? null : <option value={value}>an endpoint this organisation no longer has</option>}
        </select>
      ) : (
        <Missing what="announcement endpoints" to="/announcement-endpoints" />
      )}
      <span className="hint">
        Asked for audio once, with the call's context, when the call reaches this block; played to the end,
        then the call carries on. If it cannot be had, the call takes the unavailable output. It is stored as
        the endpoint itself rather than its name, so renaming one leaves every flow that names it unchanged.
      </span>
    </div>
  );
}

/**
 * Which of the organisation's other flows a go to flow block hands the call to.
 *
 * Only flows that go the same way as this one, and never this one: the validator refuses both, so they are
 * not offered. The names are offered and the id is stored, so renaming a flow leaves the block pointing at
 * the same one. A flow with no live version is offered with a note, as the validator warns of it: the call
 * is handed to the live version, so until there is one the block's call takes the unavailable output. A flow
 * the organisation no longer has stays chosen and says so rather than being quietly repointed.
 */
function FlowPicker({
  flows,
  direction,
  own,
  value,
  onChange,
  onOpenFlow,
}: {
  flows: FlowSummary[];
  direction: FlowDirection;
  own: string | undefined;
  value: string;
  onChange: (flow: string) => void;
  onOpenFlow?: (flow: string) => void;
}) {
  const select = useId();
  const choices = flowChoices(flows, direction, own ?? "");
  const target = flowTarget(flows, value);
  const known = target.state !== "missing";
  return (
    <div className="field">
      <label className="label" htmlFor={select}>
        Flow
      </label>
      {choices.length || !known ? (
        <select id={select} className="select" value={value} onChange={(event) => onChange(event.target.value)}>
          <option value="">Not set — choose a flow</option>
          {choices.map((choice) => (
            <option key={choice.id} value={choice.id}>
              {choice.live ? choice.name : `${choice.name} (not live)`}
            </option>
          ))}
          {known ? null : <option value={value}>a flow this organisation no longer has</option>}
        </select>
      ) : (
        <span className="hint">
          No other flow goes {direction === "outbound" ? "out" : "in"} yet. <Link to="/flows">Make one</Link> and it appears here.
        </span>
      )}
      {target.state === "found" && target.flow.live_version === null ? (
        <span className="hint">Not live: it has no published version, so a call handed to it takes the unavailable output.</span>
      ) : null}
      {target.state === "found" && onOpenFlow ? (
        <a
          className="hint"
          href={appUrl(`/flows/${target.flow.id}`)}
          onClick={(event) => {
            event.preventDefault();
            onOpenFlow(target.flow.id);
          }}
        >
          Open {target.flow.name}
        </a>
      ) : null}
      <span className="hint">
        The call carries on from the start of that flow's live version, and takes the unavailable output if it
        cannot be had. It is stored as the flow itself rather than its name, so renaming one leaves every flow
        that names it unchanged.
      </span>
    </div>
  );
}

/**
 * Which of the organisation's transfer destinations a voice block's bot is told about. Absent is every one of
 * them, including any added later; ticking one off is what makes the block name only some. A name the
 * organisation no longer lists stays shown and ticked, so the picker does not contradict the validator's error.
 */
function DestinationSubset({
  all,
  value,
  onChange,
}: {
  all: string[];
  value: string[] | undefined;
  onChange: (destinations: string[] | undefined) => void;
}) {
  const gone = (value ?? []).filter((name) => !all.includes(name));
  return (
    <Field label="Transfer destinations" hint={describeSubset(value, all)}>
      <span className="stack-tight">
        {all.length ? (
          <label className="row" style={{ gap: 8 }}>
            <input type="checkbox" checked={value === undefined} onChange={(event) => onChange(event.target.checked ? undefined : [...all])} />
            Every one, including any added later
          </label>
        ) : (
          <Missing what="transfer destinations" to="/settings" />
        )}
        {value === undefined
          ? null
          : all.map((name) => (
              <label key={name} className="row" style={{ gap: 8 }}>
                <input
                  type="checkbox"
                  checked={value.includes(name)}
                  onChange={(event) => onChange([...withSubset(value, name, event.target.checked, all), ...gone])}
                />
                <span className="mono">{name}</span>
              </label>
            ))}
        {gone.map((name) => (
          <label key={name} className="row" style={{ gap: 8 }}>
            <input type="checkbox" checked onChange={() => onChange(value?.filter((candidate) => candidate !== name))} />
            <span className="mono">{name}</span> <span className="faint">(this organisation no longer lists it)</span>
          </label>
        ))}
      </span>
    </Field>
  );
}

/**
 * The trunks a block places its call through, in the order they were switched on. A trunk the organisation no
 * longer has stays shown and switched on, with the id the validator's error names, so it can be switched off.
 */
export function TrunkSwitches({
  directory,
  value,
  onChange,
}: {
  directory: Directory;
  value: string[];
  onChange: (trunks: string[]) => void;
}) {
  const without = (id: string) => value.filter((candidate) => candidate !== id);
  const gone = directory.loaded ? value.filter((id) => !directory.trunks.some((trunk) => trunk.id === id)) : [];
  return (
    <div className="stack-tight">
      {directory.trunks.length ? (
        directory.trunks.map((trunk) => (
          <SwitchRow
            key={trunk.id}
            label={trunk.name}
            on={value.includes(trunk.id)}
            onChange={(on) => onChange(on ? [...value, trunk.id] : without(trunk.id))}
          />
        ))
      ) : (
        <Missing what="trunks" to="/trunks" />
      )}
      {gone.map((id) => (
        <SwitchRow key={id} label="a trunk this organisation no longer has" hint={id} on onChange={() => onChange(without(id))} />
      ))}
    </div>
  );
}

/**
 * What an inbound flow claims: numbers one by one, blocks of consecutive numbers, and every other number
 * of the organisation. A call takes the most specific of the three that matches it, which is the order
 * they are shown in — a number named here beats a block that holds it, and both beat every other number.
 */
function InboundSettings({
  block,
  onChange,
}: {
  block: Extract<Block, { type: "inbound" }>;
  onChange: (block: Block) => void;
}) {
  const setRange = (index: number, range: NumberRange) =>
    onChange({
      ...block,
      ranges: block.ranges.map((candidate, other) => (other === index ? range : candidate)),
    });
  // Only digits and a leading +, the same as the numbers field: a block's ends are numbers.
  const digits = (text: string) => text.replace(/[^0-9+]/g, "");
  // A claim outside the organisation's numbers is refused at publish, so say so while it is typed. Held back
  // until the list has loaded, which would otherwise flag every number.
  const owned = useOwnedEntries();
  const loaded = useDirectory().loaded;
  const unowned = loaded ? [...unownedClaims(block.numbers, owned), ...unownedBlocks(block.ranges, owned)] : [];
  return (
    <>
      <Field
        label="Numbers"
        hint={
          unowned.length > 0
            ? `Not among the organisation's numbers: ${unowned.join(", ")}. Add them under Trunks first, or publishing is refused.`
            : "One per line, as callers dial them. A number leads to one flow."
        }
      >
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

      <div className="stack-tight">
        <span className="section-title">Blocks of numbers</span>
        <span className="hint">
          A range you were given as a block, claimed without a row per number. Both ends are included, and
          both need the same number of digits. A number listed above wins over a block holding it.
        </span>
        {block.ranges.map((range, index) => (
          <div key={index} className="case-row">
            <input
              className="input mono"
              value={range.from}
              aria-label="First number of the block"
              placeholder="+15550140"
              onChange={(event) => setRange(index, { ...range, from: digits(event.target.value) })}
            />
            <span className="faint">to</span>
            <input
              className="input mono"
              value={range.to}
              aria-label="Last number of the block"
              placeholder="+15550149"
              onChange={(event) => setRange(index, { ...range, to: digits(event.target.value) })}
            />
            <button
              className="ghost"
              type="button"
              aria-label="Remove block"
              onClick={() =>
                onChange({ ...block, ranges: block.ranges.filter((_, other) => other !== index) })
              }
            >
              <Icon name="trash" size={14} />
            </button>
          </div>
        ))}
        <button
          className="btn small"
          type="button"
          onClick={() => onChange({ ...block, ranges: [...block.ranges, { from: "", to: "" }] })}
        >
          <Icon name="plus" size={13} strokeWidth={1.8} />
          Add a block
        </button>
      </div>

      <div className="field">
        <label className="picker-row" style={{ paddingLeft: 0 }}>
          <input
            type="checkbox"
            checked={block.catch_all}
            onChange={(event) => onChange({ ...block, catch_all: event.target.checked })}
          />
          <span>Take every other number of this organisation</span>
        </label>
        <span className="hint">
          Any number your carrier offers that no flow of yours claims comes here, instead of being refused.
          One flow per organisation. It only ever applies to calls arriving over your own trunks, so it
          opens nothing up to anybody else.
        </span>
      </div>
    </>
  );
}

/**
 * The override an override block branches on. Its name and state belong to the override, so they are
 * saved at once and shared by every flow that uses it; the block itself only says which one.
 */
function OverrideSettings({
  block,
  directory,
  onChange,
}: {
  block: Extract<Block, { type: "override" }>;
  directory: Directory;
  onChange: (block: Block) => void;
}) {
  const toggle = directory.toggles.find((candidate) => candidate.id === block.toggle);
  const others = directory.toggles.filter((candidate) => candidate.id !== block.toggle);
  const [making, setMaking] = useState(false);
  // Overrides are the schedules section's: a flows member picks one that exists but may not make one.
  const mayMake = holds(useAccess(), "schedules");

  const makeNew = async () => {
    setMaking(true);
    try {
      const created = await makeOverride(directory.toggles);
      onChange({ ...block, toggle: created.id });
    } catch (error) {
      toastError(error);
    } finally {
      setMaking(false);
    }
  };

  return (
    <>
      {toggle ? (
        <OverrideControls key={toggle.id} toggle={toggle} />
      ) : (
        <div className="stack-tight">
          <div className="notice warn">
            <Icon name="warning" />
            <span>{block.toggle ? "The override this block branched on no longer exists." : "This block has no override yet."}</span>
          </div>
          <button className="btn small" type="button" disabled={making || !mayMake} title={mayMake ? undefined : missing("schedules")} onClick={() => void makeNew()}>
            <Icon name="plus" size={13} strokeWidth={1.8} />
            Make a new override
          </button>
          {mayMake ? null : <span className="hint">Making an override needs the schedules section: ask an administrator for it.</span>}
        </div>
      )}
      {others.length ? (
        <Field label="Share an override" hint="Several flows can follow one override, such as night service.">
          <select
            className="select"
            value=""
            onChange={(event) => {
              if (event.target.value) onChange({ ...block, toggle: event.target.value });
            }}
          >
            <option value="">Use another override…</option>
            {others.map((other) => (
              <option key={other.id} value={other.id}>
                {`${other.name} · ${stateName(other.on)}`}
              </option>
            ))}
          </select>
        </Field>
      ) : null}
    </>
  );
}

/**
 * What a Set call handling block does to the extension that placed the call.
 *
 * There is no extension to pick, deliberately: the block changes the settings of whichever phone placed
 * the call, so it is reached from a feature code or another flow an own phone dials, and a call that is
 * not from one of the organisation's phones leaves it by `failed`.
 */
/**
 * A language tag typed as text. Only a tag that passes is written into the flow, so the document is never
 * one the server would refuse; what is typed meanwhile stays in the box with the reason beside it.
 */
function LanguageInput({ label, hint, value, onChange }: { label: string; hint?: string; value: string; onChange: (tag: string) => void }) {
  const [text, setText] = useState(value);
  const problem = translateLanguageProblem(text);
  return (
    <Field label={label} hint={problem ?? hint}>
      <input
        className="input mono"
        value={text}
        placeholder="en-GB"
        aria-invalid={problem !== null}
        onChange={(event) => {
          setText(event.target.value);
          const tag = translateLanguageValue(event.target.value);
          if (tag !== null) onChange(tag);
        }}
      />
    </Field>
  );
}

function TranslateSettings({
  block,
  onChange,
}: {
  block: Extract<Block, { type: "translate" }>;
  onChange: (block: Block) => void;
}) {
  const callee = block.callee_language;
  const same = sameLanguageProblem(block.caller_language, callee);
  const setCallee = (next: CalleeLanguage) => onChange({ ...block, callee_language: next });
  return (
    <>
      <div className="notice warn">
        <Icon name="warning" />
        <span>
          Once the call connects, <b>both sides of the conversation are sent to the translator</b> this
          organisation has set up, and each party hears only its translation. This step is the consent: a call
          that does not reach it is not translated. If the organisation has no translator, the call connects
          directly and leaves by the step's failed port.
        </span>
      </div>
      <LanguageInput
        label="The caller speaks"
        hint="A language tag: en, nl, zh-Hant, en-GB or es-419."
        value={block.caller_language}
        onChange={(caller_language) => onChange({ ...block, caller_language })}
      />
      <Field label="The other party speaks">
        <div className="seg" style={{ marginBottom: 8 }}>
          <button type="button" className={callee.kind === "answering_user" ? "on" : ""} onClick={() => setCallee(calleeWithKind(callee, "answering_user"))}>
            Whoever answers
          </button>
          <button type="button" className={callee.kind === "fixed" ? "on" : ""} onClick={() => setCallee(calleeWithKind(callee, "fixed"))}>
            One language
          </button>
        </div>
      </Field>
      {callee.kind === "answering_user" ? (
        <LanguageInput
          key="answering_user"
          label="If they have not set one"
          hint="The language of the user who answers comes from their own settings; this is used for a user who has none."
          value={callee.fallback}
          onChange={(fallback) => setCallee({ kind: "answering_user", fallback })}
        />
      ) : (
        <LanguageInput
          key="fixed"
          label="Language"
          value={callee.language}
          onChange={(language) => setCallee({ kind: "fixed", language })}
        />
      )}
      {same ? <span className="hint">{same}</span> : null}
      <span className="hint">
        Which translator is used is set once for the organisation, under Translator, so this step names none.
        If there is none the call takes the step's <b>not translated</b> output and carries on. Put the step
        before the ring, queue or dial that connects the other party, and not before a voice bot.
      </span>
    </>
  );
}

function SetCallHandlingSettings({
  block,
  onChange,
}: {
  block: Extract<Block, { type: "set_call_handling" }>;
  onChange: (block: Block) => void;
}) {
  const change = block.change;
  const set = (next: CallHandlingChange) => onChange({ ...block, change: next });
  const starts: { kind: CallHandlingChange["kind"]; label: string; start: CallHandlingChange }[] = [
    { kind: "do_not_disturb", label: "Do not disturb", start: { kind: "do_not_disturb", state: "on" } },
    { kind: "forward", label: "Forward calls", start: { kind: "forward", when: "always", target: "" } },
    { kind: "cancel_forward", label: "Cancel a forward", start: { kind: "cancel_forward", when: "always" } },
  ];
  const whens = ["always", "busy", "no_answer"] as const;
  return (
    <>
      <Field
        label="What it changes"
        hint="Only the extension that placed the call. A call from a carrier has none and takes the failed port."
      >
        <select
          className="select"
          value={change.kind}
          onChange={(event) => {
            const chosen = starts.find((candidate) => candidate.kind === event.target.value);
            if (chosen) set(chosen.start);
          }}
        >
          {starts.map((candidate) => (
            <option key={candidate.kind} value={candidate.kind}>
              {candidate.label}
            </option>
          ))}
        </select>
      </Field>
      {change.kind === "do_not_disturb" ? (
        <Field label="Which way">
          <div className="seg">
            {(["on", "off", "flip"] as const).map((state) => (
              <button
                key={state}
                type="button"
                className={change.state === state ? "on" : ""}
                onClick={() => set({ kind: "do_not_disturb", state })}
              >
                {state === "flip" ? "Flip it" : `Turn it ${state}`}
              </button>
            ))}
          </div>
        </Field>
      ) : null}
      {change.kind === "forward" || change.kind === "cancel_forward" ? (
        <Field label="Which forward" hint="Every call, a call that finds the phone busy, or one it rings without an answer.">
          <div className="seg">
            {[...whens, ...(change.kind === "cancel_forward" ? (["all"] as const) : [])].map((when) => (
              <button
                key={when}
                type="button"
                className={change.when === when ? "on" : ""}
                onClick={() =>
                  change.kind === "forward"
                    ? set({ ...change, when: when as (typeof whens)[number] })
                    : set({ kind: "cancel_forward", when })
                }
              >
                {when === "no_answer" ? "No answer" : when === "all" ? "All three" : when === "busy" ? "Busy" : "Always"}
              </button>
            ))}
          </div>
        </Field>
      ) : null}
      {change.kind === "forward" ? (
        <Field
          label="Forward to"
          hint="An extension number, or a number outside as the phone dials it. It is read with your dialling plan, and an emergency number is refused."
        >
          <input
            className="input mono"
            value={change.target}
            placeholder="201"
            onChange={(event) => set({ ...change, target: event.target.value })}
          />
        </Field>
      ) : null}
    </>
  );
}

/**
 * Which switch to flip and which way.
 *
 * Deliberately NOT the Override block's form. That one shows where the switch is now and lets an
 * operator flip it from the canvas, because a block that branches on a switch is read by asking what
 * it is doing right now. This block does not read the switch, it writes it, so showing its live state
 * here would invite somebody to flip it by hand while editing the thing that flips it.
 */
function SetOverrideSettings({
  block,
  directory,
  onChange,
}: {
  block: Extract<Block, { type: "set_override" }>;
  directory: Directory;
  onChange: (block: Block) => void;
}) {
  const [making, setMaking] = useState(false);
  // Overrides are the schedules section's: a flows member picks one that exists but may not make one.
  const mayMake = holds(useAccess(), "schedules");

  const makeNew = async () => {
    setMaking(true);
    try {
      const created = await makeOverride(directory.toggles);
      onChange({ ...block, toggle: created.id });
    } catch (error) {
      toastError(error);
    } finally {
      setMaking(false);
    }
  };

  const states: { value: typeof block.state; label: string }[] = [
    { value: "on", label: "Turn it on" },
    { value: "off", label: "Turn it off" },
    { value: "flip", label: "Flip it" },
  ];

  return (
    <>
      <Field label="Override" hint="The switch this block sets. Any flow can branch on it afterwards.">
        {directory.toggles.length ? (
          <select
            className="select"
            value={block.toggle}
            onChange={(event) => onChange({ ...block, toggle: event.target.value })}
          >
            <option value="">Pick an override…</option>
            {directory.toggles.map((toggle) => (
              <option key={toggle.id} value={toggle.id}>
                {toggle.name}
              </option>
            ))}
          </select>
        ) : (
          <div className="stack-tight">
            <div className="notice info">
              <Icon name="toggle" />
              <span>There are no overrides yet.</span>
            </div>
            <button className="btn small" type="button" disabled={making || !mayMake} title={mayMake ? undefined : missing("schedules")} onClick={() => void makeNew()}>
              <Icon name="plus" size={13} strokeWidth={1.8} />
              Make a new override
            </button>
            {mayMake ? null : <span className="hint">Making an override needs the schedules section: ask an administrator for it.</span>}
          </div>
        )}
      </Field>
      <Field
        label="What it does"
        hint={
          block.state === "flip"
            ? "Two callers flipping at once leave it where it started. Two blocks set to on and off are safer."
            : "Running it twice leaves the switch where it is, which is what makes it safe to repeat."
        }
      >
        <div className="seg">
          {states.map((state) => (
            <button
              key={state.value}
              type="button"
              className={block.state === state.value ? "on" : ""}
              onClick={() => onChange({ ...block, state: state.value })}
            >
              {state.label}
            </button>
          ))}
        </div>
      </Field>
    </>
  );
}

/** An override's name and state, each saved as soon as it changes. */
function OverrideControls({ toggle }: { toggle: Toggle }) {
  const [name, setName] = useState(toggle.name);
  const [flipping, setFlipping] = useState(false);
  // Naming and flipping an override change it for every flow: the schedules section's, not the flow editor's.
  const mayChange = holds(useAccess(), "schedules");

  const rename = async () => {
    const wanted = name.trim();
    if (wanted === toggle.name) {
      setName(toggle.name);
      return;
    }
    try {
      await api.toggles.update(toggle.id, wanted, toggle.on);
      await refresh("toggles");
      setName(wanted);
    } catch (error) {
      toastError(error);
      setName(toggle.name);
    }
  };

  const flip = async (on: boolean) => {
    setFlipping(true);
    try {
      await flipOverride(toggle, on);
    } catch (error) {
      toastError(error);
    } finally {
      setFlipping(false);
    }
  };

  return (
    <>
      <Field label="Override name" hint="The override's own name, the same in every flow that uses it.">
        <input
          className="input"
          value={name}
          readOnly={!mayChange}
          title={mayChange ? undefined : missing("schedules")}
          onChange={(event) => setName(event.target.value)}
          onBlur={() => void rename()}
          onKeyDown={(event) => {
            if (event.key === "Enter") event.currentTarget.blur();
          }}
        />
      </Field>
      {/* Not a Field: a label around the switch would flip it on a click anywhere in the label. */}
      <div className="field">
        <span className="label">State</span>
        <div className="switch-row">
          <OverrideState on={toggle.on} />
          <span className="row">
            <span className={toggle.on ? "faint" : undefined}>Normal</span>
            <Switch on={toggle.on} label={`Set ${toggle.name} to override`} disabled={flipping || !mayChange} onChange={(on) => void flip(on)} />
            <span className={toggle.on ? undefined : "faint"}>Override</span>
          </span>
        </div>
        <span className="hint">
          {mayChange
            ? "Flipping it applies at once, without publishing, to every flow that uses this override."
            : "Naming and flipping an override needs the schedules section: ask an administrator for it."}
        </span>
      </div>
    </>
  );
}

function Settings({
  block,
  directory,
  editing,
  flowId,
  onOpenFlow,
  variables,
  onChange,
  onOpen,
}: {
  block: Block;
  directory: Directory;
  /** The flow being edited, whose direction a go to flow block's target must share. */
  editing: Flow;
  flowId?: string;
  onOpenFlow?: (flow: string) => void;
  variables: FlowVariables;
  onChange: (block: Block) => void;
  /** Opens the drawer on the one `field` names (`id`), or on a new one for it (null). */
  onOpen: (field: ResourceField, id: string | null) => void;
}) {
  switch (block.type) {
    case "inbound":
      return <InboundSettings block={block} onChange={onChange} />;

    case "time_schedule":
      return (
        <ResourcePicker
          label="Schedule"
          hint="Its hours and holidays decide which port the call leaves by."
          field="schedule"
          choices={directory.schedules}
          value={block.schedule}
          none="Choose a schedule…"
          empty="No schedules yet."
          edit="Edit schedule"
          make="New schedule"
          onChange={(schedule) => onChange({ ...block, schedule })}
          onOpen={onOpen}
        />
      );

    case "override":
      return <OverrideSettings block={block} directory={directory} onChange={onChange} />;

    case "set_override":
      return <SetOverrideSettings block={block} directory={directory} onChange={onChange} />;

    case "set_call_handling":
      return <SetCallHandlingSettings block={block} onChange={onChange} />;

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
                  cases: [...block.cases, { port: freePortId(block, "case"), matcher: { kind: "equals", value: "" } }],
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
        <PromptPicker
          label="Prompt"
          hint="Played once, then the call carries on."
          field="prompt"
          directory={directory}
          value={block.prompt}
          onChange={(prompt) => onChange({ ...block, prompt })}
          onOpen={onOpen}
        />
      );

    case "remote_announcement":
      return (
        <EndpointPicker
          endpoints={directory.announcementEndpoints}
          provided={directory.providedAnnouncementEndpoint[0] ?? null}
          value={block.endpoint}
          onChange={(endpoint) => onChange({ ...block, endpoint })}
        />
      );

    case "go_to_flow":
      return (
        <FlowPicker
          flows={directory.flows}
          direction={directionOfEdited(directory.flows, flowId, editing)}
          own={flowId}
          value={block.flow}
          onChange={(target) => onChange({ ...block, flow: target })}
          onOpenFlow={onOpenFlow}
        />
      );

    case "ivr_menu": {
      const setOption = (index: number, option: IvrOption) =>
        onChange({ ...block, options: block.options.map((candidate, other) => (other === index ? option : candidate)) });
      return (
        <>
          <PromptPicker
            label="Menu prompt"
            hint="Keys pressed during it are heard, so the caller can press through it."
            field="prompt"
            directory={directory}
            value={block.prompt}
            onChange={(prompt) => onChange({ ...block, prompt })}
            onOpen={onOpen}
          />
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
          <PromptPicker
            label="After a wrong key"
            hint="Played before the menu repeats."
            field="invalid_prompt"
            directory={directory}
            value={block.invalid_prompt ?? ""}
            none="Nothing, repeat the menu"
            onChange={(prompt) => onChange({ ...block, invalid_prompt: prompt || null })}
            onOpen={onOpen}
          />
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
                  options: [...block.options, { digits: freeDigits(block.options), port: freePortId(block, "option") }],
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

    case "divert": {
      const target = block.target;
      return (
        <>
          <Field
            label="Forward to"
            hint="An extension of yours, or a number outside sent through a trunk."
          >
            <div className="seg">
              <button
                type="button"
                className={target.to === "extension" ? "on" : ""}
                onClick={() =>
                  onChange({
                    ...block,
                    target: { to: "extension", extension: directory.extensions[0]?.number ?? "" },
                  })
                }
              >
                An extension
              </button>
              <button
                type="button"
                className={target.to === "number" ? "on" : ""}
                onClick={() =>
                  onChange({
                    ...block,
                    target: {
                      to: "number",
                      number: "",
                      trunks: directory.trunks[0] ? [directory.trunks[0].id] : [],
                      send_as: { form: "e164" },
                      caller_id: { from: "caller" },
                    },
                  })
                }
              >
                A number outside
              </button>
            </div>
          </Field>
          {target.to === "extension" ? (
            <Field label="Extension">
              {directory.extensions.length ? (
                <select
                  className="select"
                  value={target.extension}
                  onChange={(event) =>
                    onChange({ ...block, target: { to: "extension", extension: event.target.value } })
                  }
                >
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
          ) : (
            <>
              <Field label="Number">
                <input
                  className="input mono"
                  value={target.number}
                  placeholder="+15550188"
                  onChange={(event) =>
                    onChange({ ...block, target: { ...target, number: event.target.value } })
                  }
                />
              </Field>
              <Field label="Trunks" hint="Tried in order. A second one is a fallback for a carrier that is down.">
                <TrunkSwitches
                  directory={directory}
                  value={target.trunks}
                  onChange={(trunks) => onChange({ ...block, target: { ...target, trunks } })}
                />
              </Field>
              <Field label="Send the number as" hint="What the carrier expects on the wire.">
                <select
                  className="select"
                  value={target.send_as.form}
                  onChange={(event) => {
                    const form = event.target.value as NumberForm["form"];
                    onChange({
                      ...block,
                      target: {
                        ...target,
                        send_as: form === "digits" ? { form, strip_prefix: "", prepend: "" } : { form },
                      },
                    });
                  }}
                >
                  {(Object.keys(NUMBER_FORM_LABELS) as NumberForm["form"][]).map((form) => (
                    <option key={form} value={form}>
                      {NUMBER_FORM_LABELS[form]}
                    </option>
                  ))}
                </select>
              </Field>
              <Field
                label="Show the far end"
                hint="A forwarded call usually presents whoever is calling; the diversion headers say whose call it was. The trunk decides which of that and its own account goes in the From."
              >
                <select
                  className="select"
                  value={target.caller_id.from}
                  onChange={(event) => {
                    const from = event.target.value as CallerId["from"];
                    onChange({
                      ...block,
                      target: {
                        ...target,
                        caller_id: from === "fixed" ? { from, number: "" } : { from },
                      },
                    });
                  }}
                >
                  {DIVERT_CALLER_IDS.map((from) => (
                    <option key={from} value={from}>
                      {CALLER_ID_LABELS[from]}
                    </option>
                  ))}
                </select>
              </Field>
              {target.caller_id.from === "fixed" ? (
                <Field label="The number to show">
                  <OwnNumberSelect
                    label="The number to show"
                    value={target.caller_id.number}
                    onChange={(number) =>
                      onChange({
                        ...block,
                        target: {
                          ...target,
                          caller_id: { from: "fixed", number },
                        },
                      })
                    }
                  />
                </Field>
              ) : null}
            </>
          )}
          <Field
            label="Tell the far end why"
            hint="Not decoration: a mailbox at the other end greets the caller differently for someone busy than for someone who did not answer, and a carrier reads it before forwarding the call on again."
          >
            <select
              className="select"
              value={block.reason}
              onChange={(event) => onChange({ ...block, reason: event.target.value as DivertReason })}
            >
              {DIVERT_REASONS.map((reason) => (
                <option key={reason} value={reason}>
                  {DIVERT_REASON_LABELS[reason]}
                </option>
              ))}
            </select>
          </Field>
          <Field label="Ring for">
            <NumberInput value={block.ring_secs} min={1} max={600} suffix="s" onChange={(value) => onChange({ ...block, ring_secs: value ?? 25 })} />
          </Field>
          <p className="hint">
            The call is forwarded while it is still ringing, so it cannot follow an announcement, a
            menu or a queue: those answer the caller.
          </p>
        </>
      );
    }

    case "pick_up":
      return (
        <>
          <Field
            label="Whose call"
            hint="Reached by a feature code in practice: dialled bare it takes any, and with an extension after it, that one's."
          >
            <div className="seg" style={{ marginBottom: 8 }}>
              <button
                type="button"
                className={block.from.kind === "any_extension" ? "on" : ""}
                onClick={() => onChange({ ...block, from: { kind: "any_extension" } })}
              >
                Anyone's
              </button>
              <button
                type="button"
                className={block.from.kind === "extension" ? "on" : ""}
                onClick={() => onChange({ ...block, from: { kind: "extension", extension: "" } })}
              >
                One extension's
              </button>
            </div>
            {block.from.kind === "extension" ? (
              directory.extensions.length ? (
                <select
                  className="select"
                  value={block.from.extension}
                  onChange={(event) => onChange({ ...block, from: { kind: "extension", extension: event.target.value } })}
                >
                  <option value="">Choose an extension…</option>
                  {directory.extensions.map((extension) => (
                    <option key={extension.number} value={extension.number}>
                      {extension.number} · {extension.name}
                    </option>
                  ))}
                </select>
              ) : (
                <Missing what="extensions" to="/extensions" />
              )
            ) : (
              <div className="faint">Whichever call has been ringing longest.</div>
            )}
          </Field>
        </>
      );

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
          <ResourcePicker
            label="Queue"
            hint="Its agents, strategy and hold music are the queue's own, the same in every flow that uses it."
            field="queue"
            choices={directory.queues}
            value={block.queue}
            none="Choose a queue…"
            empty="No queues yet."
            edit="Edit queue"
            make="New queue"
            onChange={(queue) => onChange({ ...block, queue })}
            onOpen={onOpen}
          />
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

    case "dial_out":
      return (
        <>
          <Field label="Where it goes">
            <SwitchRow
              label="To a WhatsApp user"
              hint="Call the dialled number on WhatsApp from one of your business numbers that has its SIP password stored. Meta applies its own opt-in rules to calls a business starts."
              on={block.whatsapp !== undefined}
              onChange={(on) =>
                onChange(
                  on
                    ? {
                        ...block,
                        whatsapp: { business_number: "" },
                        trunks: [],
                        every_outbound_trunk: undefined,
                        inbound_trunk_first: undefined,
                        number: { form: "e164" },
                        caller_id: { from: "trunk" },
                      }
                    : { ...block, whatsapp: undefined },
                )
              }
            />
          </Field>
          <Field
            label="Number to call"
            hint="A Prepare bot block's dial outputs carry a number from the bot. One of your own extensions rings directly, except on WhatsApp."
          >
            <select
              className="select"
              value={block.to ? "prepared" : "dialled"}
              onChange={(event) =>
                onChange({
                  ...block,
                  to: event.target.value === "prepared" ? { from: "variable", name: PREPARED_NUMBER } : undefined,
                })
              }
            >
              <option value="dialled">The number that was dialled</option>
              <option value="prepared">The number the bot gave</option>
            </select>
          </Field>
          {block.whatsapp ? (
            <>
              <Field label="Business number" hint="The number the call comes from, in international form.">
                <input
                  className="input mono"
                  value={block.whatsapp.business_number}
                  placeholder="+442079460120"
                  spellCheck={false}
                  onChange={(event) => onChange({ ...block, whatsapp: { business_number: event.target.value.trim() } })}
                />
              </Field>
              <Field label="Ring for">
                <NumberInput value={block.ring_secs} min={1} max={600} suffix="seconds" onChange={(value) => onChange({ ...block, ring_secs: value ?? 30 })} />
              </Field>
            </>
          ) : (
            <>
          <Field label="Trunks" hint="Tried in order. A second one is a fallback for a carrier that is down, not a second call.">
            <SwitchRow
              label="Every outbound trunk"
              hint="The organisation's trunks that carry calls out, in name order, as they are when the call is placed."
              on={block.every_outbound_trunk === true}
              onChange={(on) =>
                onChange(
                  on
                    ? { ...block, every_outbound_trunk: true, trunks: [] }
                    : { ...block, every_outbound_trunk: undefined },
                )
              }
            />
            {block.every_outbound_trunk ? null : (
              <TrunkSwitches directory={directory} value={block.trunks} onChange={(trunks) => onChange({ ...block, trunks })} />
            )}
            <SwitchRow
              label="Try the trunk the call came in on first"
              hint="A call that arrived over one of your trunks leaves over that one first, then the others in the order above. A call from a phone, or placed through the API, keeps the order."
              on={block.inbound_trunk_first === true}
              onChange={(on) => onChange({ ...block, inbound_trunk_first: on ? true : undefined })}
            />
          </Field>
          <Field label="Send the number as" hint="What the carrier expects on the wire.">
            <select
              className="select"
              value={block.number.form}
              onChange={(event) => {
                const form = event.target.value as NumberForm["form"];
                onChange({
                  ...block,
                  number: form === "digits" ? { form, strip_prefix: "", prepend: "" } : { form },
                });
              }}
            >
              {(Object.keys(NUMBER_FORM_LABELS) as NumberForm["form"][]).map((form) => (
                <option key={form} value={form}>
                  {NUMBER_FORM_LABELS[form]}
                </option>
              ))}
            </select>
          </Field>
          {block.number.form === "digits" ? (
            <>
              <Field label="Strip from the front">
                <input
                  className="input mono"
                  value={block.number.strip_prefix}
                  onChange={(event) =>
                    onChange({ ...block, number: { form: "digits", strip_prefix: event.target.value, prepend: block.number.form === "digits" ? block.number.prepend : "" } })
                  }
                />
              </Field>
              <Field label="Put in front">
                <input
                  className="input mono"
                  value={block.number.prepend}
                  onChange={(event) =>
                    onChange({ ...block, number: { form: "digits", strip_prefix: block.number.form === "digits" ? block.number.strip_prefix : "", prepend: event.target.value } })
                  }
                />
              </Field>
            </>
          ) : null}
          <Field label="Show the far end" hint="A carrier will not present a number it did not assign; anything else may arrive withheld. Whoever is calling shows the calling extension's own caller ID, or the trunk's number when it has none. The number that was dialled shows it when it is assigned to the trunk the call leaves through, and the trunk's own number otherwise.">
            <select
              className="select"
              value={block.caller_id.from}
              onChange={(event) => {
                const from = event.target.value as CallerId["from"];
                onChange({ ...block, caller_id: from === "fixed" ? { from, number: "" } : { from } });
              }}
            >
              {(Object.keys(CALLER_ID_LABELS) as CallerId["from"][]).map((from) => (
                <option key={from} value={from}>
                  {CALLER_ID_LABELS[from]}
                </option>
              ))}
            </select>
          </Field>
          {block.caller_id.from === "fixed" ? (
            <Field label="The number to show">
              <OwnNumberSelect
                label="The number to show"
                value={block.caller_id.number}
                onChange={(number) => onChange({ ...block, caller_id: { from: "fixed", number } })}
              />
            </Field>
          ) : null}
          <Field label="Ring for">
            <NumberInput value={block.ring_secs} min={1} max={600} suffix="seconds" onChange={(value) => onChange({ ...block, ring_secs: value ?? 30 })} />
          </Field>
            </>
          )}
        </>
      );

    case "transcribe":
      return (
        <>
          <div className="notice warn">
            <Icon name="warning" />
            <span>
              From this step on, <b>a copy of the call's audio leaves this machine</b> — both sides of the
              conversation, in the callers' own voices — and is sent to the recogniser this organisation has
              set up. The transcript is made when the call ends. Nothing else in a flow does this: a call
              that does not reach this step sends nothing.
            </span>
          </div>
          <div className="field">
            <label className="picker-row" style={{ paddingLeft: 0 }}>
              <input
                type="checkbox"
                checked={block.summarise}
                onChange={(event) => onChange({ ...block, summarise: event.target.checked })}
              />
              <span>Also summarise the call</span>
            </label>
            <span className="hint">
              A second step, and a second decision: the finished transcript is sent to the language model this
              organisation has set up, and its summary is kept with the call. Leave this off and the transcript
              goes nowhere else.
            </span>
          </div>
          <span className="hint">
            Which recogniser and which language model are used is set once for the organisation, under AI
            providers, so this step names neither. If none is set up the call takes the step's{" "}
            <b>not transcribed</b> output and carries on.
          </span>
        </>
      );

    case "listen":
      return (
        <>
          <div className="notice warn">
            <Icon name="warning" />
            <span>
              From this step on, <b>a live copy of the call's audio leaves this machine</b> and is streamed to the
              listener you choose below, in the callers' own voices. <b>Adding this step is the consent</b>: nothing
              is streamed unless a call reaches it, and the people on the call are not asked. Where the law or
              your own policy says they must be told, put an announcement before it.
            </span>
          </div>
          <VoiceBotPicker
            label="Listener"
            hint="One of the organisation's voice bots, used as a place to send audio: its address and secret are the ones set on the Voice bots page, and it receives the stream with a session token for this call. It only listens; nothing it sends is heard."
            bots={directory.voiceBots}
            provided={directory.providedVoiceBot[0]?.name ?? null}
            value={block.bot}
            onChange={(bot) => onChange({ ...block, bot })}
          />
          <Field label="Whose audio">
            <div className="seg">
              {(["both", "caller", "callee"] as const).map((direction) => (
                <button
                  key={direction}
                  type="button"
                  className={block.direction === direction ? "on" : ""}
                  onClick={() =>
                    onChange({
                      ...block,
                      direction,
                      // One party has no second channel to put anyone on, so choosing one moves stereo to mono
                      // rather than leaving a block the validator would refuse.
                      channels: direction === "both" ? block.channels : "mono",
                    })
                  }
                >
                  {direction === "both" ? "Both parties" : direction === "caller" ? "The caller" : "The callee"}
                </button>
              ))}
            </div>
          </Field>
          <Field
            label="Channels"
            hint="Stereo puts the caller on channel 0 and the callee on channel 1, so the listener can tell who spoke. Mono mixes everyone together."
          >
            <div className="seg">
              <button
                type="button"
                disabled={block.direction !== "both"}
                className={block.channels === "stereo" ? "on" : ""}
                onClick={() => onChange({ ...block, channels: "stereo" })}
              >
                Stereo
              </button>
              <button type="button" className={block.channels === "mono" ? "on" : ""} onClick={() => onChange({ ...block, channels: "mono" })}>
                Mono
              </button>
            </div>
          </Field>
          <Field label="Sample rate" hint="The rate the listener receives, whatever the call was carried at: the audio is converted to it.">
            <div className="seg">
              {(LISTEN_SAMPLE_RATES.includes(block.sample_rate) ? LISTEN_SAMPLE_RATES : [...LISTEN_SAMPLE_RATES, block.sample_rate]).map(
                (rate) => (
                  <button key={rate} type="button" className={block.sample_rate === rate ? "on" : ""} onClick={() => onChange({ ...block, sample_rate: rate })}>
                    {rate / 1000} kHz
                  </button>
                ),
              )}
            </div>
          </Field>
          <span className="hint">
            The call carries on whatever happens to the stream: a listener that is slow or goes away loses audio,
            never the call. If the organisation has no such bot, or the media engine will not start the copy, the call
            takes the <b>not listened to</b> output. While a voice bot holds the caller's leg the stream pauses, and
            it starts again when the bot lets go.
          </span>
          <span className="hint">
            A Listen step and a Transcribe step can be on one path: each streams its own copy of the call.
          </span>
        </>
      );

    case "translate":
      return <TranslateSettings block={block} onChange={onChange} />;

    case "record_call":
      return (
        <>
          <div className="notice warn">
            <Icon name="warning" />
            <span>
              From this step on, <b>the call's audio is recorded and kept</b> — both sides of the
              conversation, in the callers' own voices. <b>Recording a call without telling the people on
              it is unlawful in many places</b>, and whether it applies to you depends on where you and
              they are. Choose a notice below unless you are sure you do not need one.
            </span>
          </div>
          <PromptPicker
            label="Tell them first"
            hint="Played to both parties before the recording starts, so the recording holds the conversation and not the notice about itself."
            field="announcement"
            directory={directory}
            value={block.announcement ?? ""}
            none="Nothing, start recording at once"
            onChange={(prompt) => onChange({ ...block, announcement: prompt || null })}
            onOpen={onOpen}
          />
          <Field
            label="Record at most"
            hint="Per part of the recording. A ceiling the media engine keeps, so a call nobody hangs up cannot fill the disk."
          >
            <NumberInput
              value={Math.round(block.max_secs / 60)}
              min={1}
              max={240}
              suffix="minutes"
              onChange={(value) => onChange({ ...block, max_secs: (value ?? 60) * 60 })}
            />
          </Field>
          <span className="hint">
            This step <b>answers the call</b>, because a recording is written from the media engine's own
            side of it. A call that is recorded before it rings anybody therefore hears this PBX's
            ringback rather than the phone's own.
          </span>
          <span className="hint">
            A recorded call's audio arrives in <b>parts</b>: joining a second person to the call starts a
            new one, so there is a gap of about a second where the two are being connected. How long
            recordings are kept is set for the whole deployment, not here.
          </span>
        </>
      );

    case "voice_bot":
      return (
        <>
          <VoiceBotChoice
            directory={directory}
            bot={block.bot}
            pool={block.pool}
            onChange={(choice) => onChange(withChoice(block, choice))}
          />
          <Field
            label="What the bot is for"
            hint="Reaches the bot as its instructions for this call. With the caller's audio, it is the only thing about the call that leaves this machine."
          >
            <textarea
              className="textarea"
              rows={5}
              value={block.instructions}
              onChange={(event) => onChange({ ...block, instructions: event.target.value })}
            />
          </Field>
          <Field
            label="Longest conversation"
            hint="The most the conversation may last, counted from the answer, even while the bot is still talking, up to 14400 s (four hours). At that point the call ends the conversation and takes the unavailable output."
          >
            <NumberInput
              value={block.max_secs}
              min={1}
              max={14400}
              suffix="s"
              onChange={(value) => onChange({ ...block, max_secs: value ?? 300 })}
            />
          </Field>
          <DestinationSubset
            all={directory.transferDestinations.map((destination) => destination.name)}
            value={block.destinations}
            onChange={(destinations) => onChange({ ...block, destinations })}
          />
          {/* Both of the limits this paragraph used to state are gone, and saying them anyway was a lie
              about the product: a greeting may precede the bot, and a prompt, a recording or a ring may
              follow it. What is left is the one thing an author still has to know — the call is answered
              from here on, so the caller is connected and being billed. */}
          <p className="faint" style={{ fontSize: 12, margin: 0 }}>
            The bot answers the call if nothing already has, so the caller is connected from here on. A
            greeting may play before it, and a prompt, a recording or ringing somebody may follow it: the
            bot hands the audio back when the call leaves this block.
          </p>
        </>
      );
    case "prepare_voice_bot":
      return (
        <>
          <VoiceBotChoice
            directory={directory}
            bot={block.bot}
            pool={block.pool}
            onChange={(choice) => onChange(withChoice(block, choice))}
          />
          <Field
            label="Wait for the bot"
            hint="The caller hears ringing while the bot gets ready. If it has not said it is ready by then, the call takes the unavailable output."
          >
            <NumberInput
              value={block.max_wait_secs}
              min={1}
              max={60}
              suffix="s"
              onChange={(value) => onChange({ ...block, max_wait_secs: value ?? 10 })}
            />
          </Field>
          <p className="faint" style={{ fontSize: 12, margin: 0 }}>
            Tells the bot about the call without answering it, so put this before the first announcement. A
            Voice bot or Spoken menu later in the flow that names the same bot picks up what was prepared.
          </p>
          <p className="faint" style={{ fontSize: 12, margin: 0 }}>
            The ready and record output is for a bot that says it is ready and asks for the call to be
            recorded, so you can send that call through a Record step. Leave it unconnected and that bot takes
            the ready output like any other.
          </p>
          <p className="faint" style={{ fontSize: 12, margin: 0 }}>
            The dial outputs are for a bot that gives a number instead of taking the call. Lead them to a Dial
            out set to call the number the bot gave; dial and record is for one that also asks for a recording.
            The settings must let the bot send a caller to any number.
          </p>
        </>
      );
    case "voice_menu": {
      const setOption = (index: number, option: SpokenOption) =>
        onChange({
          ...block,
          options: block.options.map((candidate, other) => (other === index ? option : candidate)),
        });
      return (
        <>
          <VoiceBotChoice
            directory={directory}
            bot={block.bot}
            pool={block.pool}
            onChange={(choice) => onChange(withChoice(block, choice))}
          />
          <Field
            label="What to ask"
            hint="The options are sent separately, so this need not list them. Say how to handle a caller who is unclear."
          >
            <textarea
              className="textarea"
              rows={4}
              value={block.instructions}
              onChange={(event) => onChange({ ...block, instructions: event.target.value })}
            />
          </Field>
          <Field
            label="Longest conversation"
            hint="The most the conversation may last, counted from the answer, up to 14400 s (four hours). If the caller has not been understood by then, the call takes the unavailable output."
          >
            <NumberInput
              value={block.max_secs}
              min={1}
              max={14400}
              suffix="s"
              onChange={(value) => onChange({ ...block, max_secs: value ?? 120 })}
            />
          </Field>
          <DestinationSubset
            all={directory.transferDestinations.map((destination) => destination.name)}
            value={block.destinations}
            onChange={(destinations) => onChange({ ...block, destinations })}
          />
          <div className="stack-tight">
            <span className="section-title">Options</span>
            <p className="faint" style={{ fontSize: 12, margin: 0 }}>
              A call can only leave by one of these. Anything else the bot comes back with — an option it
              invented, or one a caller talked it into — takes the no-match output.
            </p>
            {block.options.map((option, index) => (
              <div key={index} className="match-case">
                <div className="case-row">
                  <input
                    className="input"
                    value={option.port}
                    aria-label="Option name"
                    onChange={(event) =>
                      setOption(index, { ...option, port: portId(event.target.value) })
                    }
                  />
                  <button
                    className="ghost"
                    type="button"
                    aria-label="Remove option"
                    onClick={() =>
                      onChange({
                        ...block,
                        options: block.options.filter((_, other) => other !== index),
                      })
                    }
                  >
                    <Icon name="trash" size={14} />
                  </button>
                </div>
                <Field
                  label="What it covers"
                  hint="Optional. What tells this option from the others: a problem with something they already have."
                >
                  <input
                    className="input"
                    value={option.description}
                    onChange={(event) =>
                      setOption(index, { ...option, description: event.target.value })
                    }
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
                  options: [...block.options, { port: freePortId(block, "option"), description: "" }],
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
    case "voicemail": {
      const chosen = isOwnMailbox(block.mailbox) ? OWN_MAILBOX : block.mailbox;
      const own = chosen === OWN_MAILBOX;
      return (
        <Field
          label="Mailbox"
          hint={
            own
              ? "Whoever was ringing when the call gave up: in a group rung in turn, its last member. Each extension has a mailbox of its own on the Extensions page."
              : "The caller hears its greeting, a beep, then records until they hang up or press #."
          }
        >
          {directory.mailboxes.length ? (
            <select
              className="select"
              value={chosen}
              onChange={(event) =>
                onChange({
                  ...block,
                  mailbox: event.target.value === OWN_MAILBOX ? RINGING_EXTENSION : event.target.value,
                })
              }
            >
              <option value="">Choose a mailbox…</option>
              <option value={OWN_MAILBOX}>{MAILBOX_OWNER_LABELS.ringing_extension}</option>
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
    }

    case "reject":
      return (
        <Field label="Reason" hint="The caller is answered with the response that says so, and the call ends here.">
          <select
            className="select"
            value={block.cause}
            onChange={(event) => onChange({ ...block, cause: event.target.value as RejectCause })}
          >
            {REJECT_CAUSES.map((cause) => (
              <option key={cause} value={cause}>
                {REJECT_CAUSE_LABELS[cause]}
              </option>
            ))}
          </select>
        </Field>
      );

    case "outbound":
      return (
        <span className="hint">
          Calls your people place start here, as do calls an inbound flow diverts back out. Nothing to
          set.
        </span>
      );

    case "destination":
      return (
        <span className="hint">
          Reads the dialled number against the organisation's dialling plan and branches on where it
          goes. Set the plan in Settings.
        </span>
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

/**
 * A schedule, queue or prompt picked from a list. The one picked is changed, or a new one made, in the
 * drawer over the inspector, and a new one is picked here as soon as it is saved.
 */
function ResourcePicker({
  label,
  hint,
  field,
  choices,
  value,
  none,
  empty,
  edit,
  make,
  onChange,
  onOpen,
}: {
  label: string;
  hint: string;
  field: ResourceField;
  choices: { id: string; name: string }[];
  value: string;
  /** The choice of none: what to do, or what picking none means. */
  none: string;
  /** Said while there is nothing to pick. */
  empty: string;
  /** The words on the buttons that open the drawer on the one picked, and on a new one. */
  edit: string;
  make: string;
  onChange: (id: string) => void;
  onOpen: (field: ResourceField, id: string | null) => void;
}) {
  const select = useId();
  const picked = value !== "" && choices.some((choice) => choice.id === value);
  // The drawer writes to another section (the block's flow is the flows section's): without it the schedule,
  // queue or prompt can be picked but not made or changed here.
  const section = sectionOf(resourceKind(field));
  const mayChange = holds(useAccess(), section);
  // Not a Field: while there is no list, a label around the buttons would press one on a click anywhere in it.
  return (
    <div className="field">
      <label className="label" htmlFor={select}>
        {label}
      </label>
      {choices.length ? (
        <select id={select} className="select" value={value} onChange={(event) => onChange(event.target.value)}>
          <option value="">{none}</option>
          {choices.map((choice) => (
            <option key={choice.id} value={choice.id}>
              {choice.name}
            </option>
          ))}
        </select>
      ) : null}
      {/* Every slot stays put, so the new button is the same element after the first one is made and focus returns to it. */}
      <div className="resource-actions">
        {choices.length ? null : <span className="hint">{empty}</span>}
        {!mayChange ? (
          <span className="hint">
            Making and changing {resourceKind(field)}s needs the {section} section: ask an administrator for it.
          </span>
        ) : null}
        {picked && mayChange ? (
          <button className="btn small" type="button" onClick={() => onOpen(field, value)}>
            {edit}
          </button>
        ) : null}
        {mayChange ? (
          <button className="btn small" type="button" onClick={() => onOpen(field, null)}>
            <Icon name={resourceKind(field) === "prompt" ? "upload" : "plus"} size={13} strokeWidth={1.8} />
            {make}
          </button>
        ) : null}
      </div>
      <span className="hint">{hint}</span>
    </div>
  );
}

function PromptPicker({
  label,
  hint,
  field,
  directory,
  value,
  none = "Choose a prompt…",
  onChange,
  onOpen,
}: {
  label: string;
  hint: string;
  field: ResourceField;
  directory: Directory;
  value: string;
  none?: string;
  onChange: (id: string) => void;
  onOpen: (field: ResourceField, id: string | null) => void;
}) {
  return (
    <ResourcePicker
      label={label}
      hint={hint}
      field={field}
      choices={directory.prompts}
      value={value}
      none={none}
      empty="No prompts yet."
      edit="Edit prompt"
      make="Upload a prompt"
      onChange={onChange}
      onOpen={onOpen}
    />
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
