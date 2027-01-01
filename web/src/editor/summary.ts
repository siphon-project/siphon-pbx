// What a block says on its card: the name it goes by, and a couple of lines of settings.

import type { Directory } from "../directory";
import { blockInfo } from "../flow/catalogue";
import { flowLabel } from "../goToFlow";
import type { Block, BotPool, FlowNode } from "../flow/model";
import { sharePercent } from "../flow/pool";
import { DIVERT_REASON_LABELS, isOwnMailbox, MAILBOX_OWNER_LABELS, REJECT_CAUSE_LABELS } from "../flow/model";
import { duration } from "../format";
import { agentSummary } from "../queueAgents";
import { OPERATOR_VOICE_BOT, operatorBotLabel } from "../voiceBot";

function promptName(directory: Directory, id: string): string {
  return directory.prompts.find((prompt) => prompt.id === id)?.name ?? "no prompt";
}

function extensionLabel(directory: Directory, number: string): string {
  const extension = directory.extensions.find((candidate) => candidate.number === number);
  return extension ? `${extension.number} ${extension.name}` : number || "no extension";
}

/** What a card says when the first trunk its block names is not one the organisation has. Never the id. */
function noTrunkLabel(trunks: string[], directory: Directory): string {
  return trunks.length && directory.loaded ? "a trunk that is gone" : "no trunk";
}

/** The line a pooled block adds under its title: how its calls are spread. */
function poolLine(pool: BotPool | undefined): string[] {
  if (!pool) return [];
  return [pool.rule === "load" ? "least busy first" : `split ${sharePercent(pool.members.map((member) => member.weight)).join(" / ")}`];
}

/**
 * Which bot a voice block hands the caller to, as a line on its card.
 *
 * Never the id: a card reading `0b6c3f5e-…` tells an author nothing, so a bot the organisation no longer
 * has is said as that rather than spelt out. A block naming none says so too — with one bot that is the
 * bot, and with several the flow cannot publish, so this is not a state to leave looking blank.
 */
function voiceBotLabel(directory: Directory, bot: string | null): string {
  if (bot === null) return "no bot named";
  if (bot === OPERATOR_VOICE_BOT) {
    const provided = directory.providedVoiceBot[0]?.name;
    return provided ? operatorBotLabel(provided) : "the operator's bot, which is not provided";
  }
  return directory.voiceBots.find((candidate) => candidate.id === bot)?.name ?? "a bot that is gone";
}

/**
 * Which endpoint a remote announcement block asks for audio, as a line on its card. Never the id: an
 * endpoint the organisation no longer has is said as that, and a block naming none says so.
 */
function endpointLabel(directory: Directory, endpoint: string): string {
  if (!endpoint) return "no endpoint";
  const own = directory.announcementEndpoints.find((candidate) => candidate.id === endpoint);
  if (own) return own.name;
  // The operator's endpoint is named by its id like any other, so a block naming it shows its name.
  const provided = directory.providedAnnouncementEndpoint.find((candidate) => candidate.id === endpoint);
  return provided?.name ?? "an endpoint that is gone";
}

/** A voice block's lines, with the missing instructions said first when there are none: the title names
 *  the bot now, so this is the only place left that says it. */
function voiceLines(instructions: string, lines: string[]): string[] {
  return instructions.trim() ? lines : ["no instructions", ...lines];
}

/** The name a block goes by when it has no label of its own. */
export function blockTitle(block: Block, directory: Directory): string {
  switch (block.type) {
    case "inbound":
      // What the block leads with, in the order a call is matched: a number, then a block of numbers, then
      // every other number. An operator scanning a canvas wants to see which of the three this flow is.
      if (block.numbers[0]) return block.numbers[0];
      const first = block.ranges[0];
      if (first) return `${first.from}-${first.to}`;
      return block.catch_all ? "any other number" : "no number yet";
    case "time_schedule":
      return directory.schedules.find((schedule) => schedule.id === block.schedule)?.name ?? "no schedule";
    case "override":
    case "set_override":
      return directory.toggles.find((toggle) => toggle.id === block.toggle)?.name ?? "no override";
    case "set_call_handling":
      return "The calling extension";
    case "set_variable":
      return block.name || "no variable";
    case "match_variable":
      return block.name || "no variable";
    case "extension_status":
      return block.extensions.length === 1 ? extensionLabel(directory, block.extensions[0] ?? "") : `${block.extensions.length} extensions`;
    case "announcement":
      return promptName(directory, block.prompt);
    case "remote_announcement":
      return endpointLabel(directory, block.endpoint);
    case "go_to_flow":
      return flowLabel(directory.flows, block.flow);
    case "ivr_menu":
      return promptName(directory, block.prompt);
    case "pick_up":
      return block.from.kind === "extension"
        ? `Pick up ${extensionLabel(directory, block.from.extension)}`
        : "Pick up any call";
    case "ring_extension":
      return extensionLabel(directory, block.extension);
    case "ring_group":
      return `${block.extensions.length} extensions`;
    case "queue":
      return directory.queues.find((queue) => queue.id === block.queue)?.name ?? "no queue";
    case "dial_out": {
      if (block.whatsapp) return block.whatsapp.business_number ? `WhatsApp from ${block.whatsapp.business_number}` : "WhatsApp";
      if (block.every_outbound_trunk) return "every outbound trunk";
      const first = directory.trunks.find((trunk) => trunk.id === block.trunks[0]);
      if (!first) return noTrunkLabel(block.trunks, directory);
      return block.trunks.length > 1 ? `${first.name} +${block.trunks.length - 1}` : first.name;
    }
    case "divert":
      if (block.target.to === "extension") return extensionLabel(directory, block.target.extension);
      return block.target.number || "no number";
    case "transcribe":
      // The title carries the summary, because that is the setting an operator scanning a canvas wants
      // to see: a transcript stays here, a summary goes to a second provider.
      return block.summarise ? "Transcribe and summarise" : "Transcribe";
    case "listen":
      return "Listen";
    case "translate":
      return "Translate";
    case "record_call":
      // The title carries whether the parties are told, because that is the setting with a legal
      // consequence and the one somebody auditing a flow is looking for.
      return block.announcement ? "Record, after a notice" : "Record";
    // The title names the bot, the way a queue block names its queue and a dial-out names its trunk: which
    // bot takes the call is the setting an author scanning a canvas wants to read. That an instruction is
    // missing moved down to the lines under it, where it is still said.
    case "voice_bot":
    case "voice_menu":
    case "prepare_voice_bot":
      return block.pool ? `${block.pool.members.length} bots` : voiceBotLabel(directory, block.bot);
    case "voicemail":
      if (isOwnMailbox(block.mailbox)) return MAILBOX_OWNER_LABELS[block.mailbox.of];
      return directory.mailboxes.find((mailbox) => mailbox.id === block.mailbox)?.name ?? "no mailbox";
    case "outbound":
      return "Outbound call";
    case "destination":
      return "Where it goes";
    case "reject":
      return REJECT_CAUSE_LABELS[block.cause];
    case "hang_up":
      return "Hang up";
  }
}

/** The mono lines under the title. */
export function blockParams(block: Block, directory: Directory): string[] {
  switch (block.type) {
    case "inbound": {
      const lines: string[] = [];
      if (block.numbers.length > 1) lines.push(`${block.numbers.length} numbers`);
      const blocks = block.ranges.length - (block.numbers.length ? 0 : 1);
      if (blocks > 0) lines.push(blocks === 1 ? "1 more block" : `${blocks} more blocks`);
      if (block.catch_all && (block.numbers.length || block.ranges.length)) lines.push("any other number");
      return lines;
    }
    case "time_schedule": {
      const schedule = directory.schedules.find((candidate) => candidate.id === block.schedule);
      if (!schedule) return [];
      return [schedule.summary[0] ?? "no opening hours", `${schedule.holidays.length} holidays`];
    }
    case "override":
      // Its state shows as a pill instead: see overrideIsOn.
      return [];
    case "set_override":
      // What it does to the switch, which is the whole of this block's settings. Not a pill
      // like the Override block's: that one shows where the switch *is*, and this one says
      // where it will put it, so showing them the same way would read as the same fact.
      return [block.state === "flip" ? "flips it" : `turns it ${block.state}`];
    case "set_call_handling":
      return [callHandlingWords(block.change)];
    case "set_variable":
      return [block.value.from === "static" ? `= ${block.value.value || "empty"}` : `= ${block.value.name}`];
    case "match_variable":
      return [`${block.cases.length} cases`];
    case "extension_status":
      return [`${block.threshold_percent}% free is “some”`];
    case "announcement": {
      const prompt = directory.prompts.find((candidate) => candidate.id === block.prompt);
      return prompt ? [duration(prompt.duration_ms)] : [];
    }
    case "remote_announcement":
    case "go_to_flow":
      return [];
    case "ivr_menu":
      return [
        `${block.options.length} options · ×${block.attempts}`,
        `wait ${Math.round(block.response_timeout_ms / 1000)} s`,
      ];
    case "voice_bot":
      return voiceLines(block.instructions, [...poolLine(block.pool), `up to ${block.max_secs} s`]);
    case "prepare_voice_bot":
      return [...poolLine(block.pool), `waits up to ${block.max_wait_secs} s`];
    case "voice_menu":
      return voiceLines(block.instructions, [
        ...poolLine(block.pool),
        `${block.options.length} spoken options`,
        `up to ${block.max_secs} s`,
      ]);
    // Nothing to say beyond the title, which already names whose call it takes.
    case "pick_up":
      return [];
    case "ring_extension":
      return [`${block.timeout_secs} s`];
    case "ring_group":
      return [block.strategy === "all" ? `ring all · ${block.timeout_secs} s` : `in turn · ${block.timeout_secs} s each`];
    case "queue": {
      const queue = directory.queues.find((candidate) => candidate.id === block.queue);
      if (!queue) return [];
      return [agentSummary(queue.members), `max wait ${duration(queue.max_wait_secs * 1000)}`];
    }
    case "dial_out": {
      // What makes this block leave differently for one call than another, said where it is read.
      const lines: string[] = [];
      if (block.to) lines.push("the number the bot gave");
      if (block.inbound_trunk_first) lines.push("the inbound trunk first");
      if (block.caller_id.from === "called_number") lines.push("shows the number dialled");
      lines.push(`${block.ring_secs} s`);
      return lines;
    }
    case "divert": {
      const why = DIVERT_REASON_LABELS[block.reason].toLowerCase();
      const target = block.target;
      if (target.to === "extension") return [`${why} · ${block.ring_secs} s`];
      const trunk = directory.trunks.find((candidate) => candidate.id === target.trunks[0]);
      return [`${why} · ${block.ring_secs} s`, trunk ? trunk.name : noTrunkLabel(target.trunks, directory)];
    }
    case "transcribe":
      // Said on the block itself and not only in the form. Someone reading a flow they did not draw
      // should be able to see that this one sends the call's audio away without opening it.
      return block.summarise ? ["call audio and transcript leave"] : ["call audio leaves"];
    case "listen": {
      // Whose audio and in what shape, then the disclosure on the block itself, for the reason a Transcribe
      // step says it: someone reading a flow they did not draw sees that the call's audio is streamed away.
      const whose = { both: "both parties", caller: "the caller", callee: "the callee" }[block.direction];
      return [
        voiceBotLabel(directory, block.bot),
        `${whose}, ${block.channels}, ${block.sample_rate / 1000} kHz`,
        "call audio streams out",
      ];
    }
    case "translate": {
      // Said on the block itself, for the reason a Transcribe step says it: both parties' speech leaves.
      const callee =
        block.callee_language.kind === "fixed"
          ? block.callee_language.language
          : `whoever answers (${block.callee_language.fallback} if unset)`;
      return [`${block.caller_language} to ${callee}`, "call audio leaves"];
    }
    case "record_call":
      // Two lines, and both earn their place on the canvas: whether the parties are told is what
      // somebody reading a flow they did not draw most needs to see without opening it, and that the
      // call is answered here is why a ring after this bridges a phone on rather than connecting it.
      return [
        block.announcement ? "the parties are told first" : "the parties are not told",
        "answers the call",
      ];
    case "voicemail": {
      // The title already says whose mailbox it is; a greeting is the mailbox's own, and which
      // mailbox that is is only known while the call runs.
      if (isOwnMailbox(block.mailbox)) return [];
      const mailbox = directory.mailboxes.find((candidate) => candidate.id === block.mailbox);
      return mailbox?.greeting ? ["own greeting"] : [];
    }
    // The title already says the reason, and the final response it becomes is the Rust model's to
    // decide; repeating the number here would be a second copy of it with nothing holding the two
    // together.
    case "outbound":
    case "destination":
    case "reject":
    case "hang_up":
      return [];
  }
}

/**
 * Whether the override an override block branches on is set to override. Undefined for any other
 * block, and when the block's override does not exist.
 */
export function overrideIsOn(block: Block, directory: Directory): boolean | undefined {
  if (block.type !== "override") return undefined;
  return directory.toggles.find((toggle) => toggle.id === block.toggle)?.on;
}

export interface NodeSummary {
  family: ReturnType<typeof blockInfo>["family"];
  icon: ReturnType<typeof blockInfo>["icon"];
  kind: string;
  title: string;
  params: string[];
  /** For an override block whose override exists, whether it is set to override. */
  overrideOn?: boolean;
}

export function nodeSummary(node: FlowNode, directory: Directory): NodeSummary {
  const info = blockInfo(node.block.type);
  return {
    family: info.family,
    icon: info.icon,
    kind: info.name,
    title: node.label?.trim() || blockTitle(node.block, directory),
    params: blockParams(node.block, directory),
    overrideOn: overrideIsOn(node.block, directory),
  };
}

/** What a Set call handling block does, for the canvas. */
function callHandlingWords(change: Extract<Block, { type: "set_call_handling" }>["change"]): string {
  switch (change.kind) {
    case "do_not_disturb":
      return change.state === "flip" ? "flips do not disturb" : `do not disturb ${change.state}`;
    case "forward":
      return `forward ${change.when.replace("_", " ")} to ${change.target || "…"}`;
    case "cancel_forward":
      return change.when === "all" ? "cancel every forward" : `cancel forward ${change.when.replace("_", " ")}`;
  }
}
