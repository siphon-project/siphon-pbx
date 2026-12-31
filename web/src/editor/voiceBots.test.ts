import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import type { VoiceBot } from "../api/types";
import type { Directory } from "../directory";
import { newBlock } from "../flow/catalogue";
import { type Block, type Flow, type FlowNode, ports } from "../flow/model";
import { OPERATOR_VOICE_BOT, noBotNamedLabel, operatorBotLabel } from "../voiceBot";
import { BlockForm } from "./BlockForm";
import { MAX_POOL_MEMBERS, poolProblems, sharePercent, startPool, withAddedMember, withMember, withoutMember } from "../flow/pool";
import { blockParams, blockTitle } from "./summary";

function bot(id: string, name: string): VoiceBot {
  return {
    id,
    name,
    // One somebody else runs, which is what the picker has always shown. Which kind a bot is decides
    // nothing here: a flow names a bot and cannot tell them apart, and that is what these tests are about.
    kind: "endpoint",
    endpoint: `wss://${id}.example.com/stream`,
    endpoint_host: `${id}.example.com`,
    is_protected: true,
    has_secret: true,
    roles: [],
    context: "none",
    context_sends: "what the server says it sends",
    media: "engine_turns",
    media_describes: "what the server says it does",
    audio: {},
    created_at: "2026-09-29T00:00:00Z",
    updated_at: "2026-09-29T00:00:00Z",
  };
}

const ASSISTANT = bot("0b6c3f5e-2a4d-4e0f-9a4b-1c2d3e4f5a6b", "Assistant");
const AFTER_HOURS = bot("1c7d4a6f-3b5e-4f10-8b5c-2d3e4f5a6b7c", "After hours");

function directoryWith(bots: VoiceBot[], provided: string | null = null): Directory {
  return {
    loaded: true,
    extensions: [],
    prompts: [],
    mailboxes: [],
    schedules: [],
    toggles: [],
    featureCodes: [],
    queues: [],
    trunks: [],
    numbers: [],
    voiceBots: bots,
    announcementEndpoints: [],
    providedAnnouncementEndpoint: [],
    providedVoiceBot: provided === null ? [] : [{ name: provided, organisations_may_add_bots: true }],
    transferDestinations: [],
    flows: [],
  };
}

const conversation = (chosen: string | null): Extract<Block, { type: "voice_bot" }> => ({
  type: "voice_bot",
  bot: chosen,
  instructions: "Answer questions about opening hours.",
  max_secs: 300,
});

const spokenMenu = (chosen: string | null): Extract<Block, { type: "voice_menu" }> => ({
  type: "voice_menu",
  bot: chosen,
  instructions: "Ask what the caller is calling about.",
  options: [{ port: "sales", description: "buying something new" }],
  max_secs: 120,
});

/** The inspector's form for one block, as static markup, with the operator's bot named `provided` if any. */
function inspector(block: Block, bots: VoiceBot[], provided: string | null = null): string {
  const node: FlowNode = { id: "voice", position: { x: 0, y: 0 }, block };
  const flow: Flow = { name: "Main line", nodes: [node], edges: [] };
  return renderToStaticMarkup(
    createElement(BlockForm, {
      node,
      flow,
      directory: directoryWith(bots, provided),
      onChange: () => {},
      onPick: () => {},
    }),
  );
}

describe("a new voice block", () => {
  /**
   * Naming the first bot here would send calls to whichever bot was created first, with nothing on the
   * canvas having said so. None named is a state the rule already has an answer for: with one bot it is
   * the bot, and with several the validator asks which rather than guessing.
   */
  it("names no bot, rather than whichever bot happens to come first", () => {
    expect(newBlock("voice_bot", {})).toEqual({ type: "voice_bot", bot: null, instructions: "", max_secs: 300 });
    expect(newBlock("voice_menu", {})).toEqual({
      type: "voice_menu",
      bot: null,
      instructions: "",
      options: [{ port: "option_1", description: "" }],
      max_secs: 120,
    });
  });
});

describe("what the picker's empty option says", () => {
  it("says what naming no bot does, which turns on how many bots there are", () => {
    expect(noBotNamedLabel(1)).toBe("Not set — the call goes to the one bot there is");
    expect(noBotNamedLabel(2)).toBe("Not set — will not publish while there are 2 bots");
    expect(noBotNamedLabel(5)).toBe("Not set — will not publish while there are 5 bots");
    expect(noBotNamedLabel(0)).toBe("Not set — there is no bot to go to");
  });

  /** The user's rule: the empty option must not read as a default worth leaving alone. */
  it("never reads as a recommendation, at any number of bots", () => {
    for (const count of [0, 1, 2, 7]) {
      const label = noBotNamedLabel(count).toLowerCase();
      expect(label).not.toContain("recommended");
      expect(label).not.toContain("default");
      expect(label).not.toContain("any bot");
      // The positive control: it does say something about what happens, so the absences above are about
      // the wording rather than about an empty string.
      expect(label.length).toBeGreaterThan(20);
    }
  });
});

describe("the bot picker in the inspector", () => {
  it("offers the organisation's bots by name and never by id", () => {
    const form = inspector(conversation(null), [ASSISTANT, AFTER_HOURS]);
    expect(form).toContain("Assistant");
    expect(form).toContain("After hours");
    // The id is the option's value, which is how a rename leaves a flow alone — but it is never the text.
    expect(form).toContain(`value="${ASSISTANT.id}"`);
    expect(form).not.toContain(`>${ASSISTANT.id}<`);
  });

  /**
   * The state to get right: a block naming no bot shows as naming no bot. Preselect a bot here and the
   * author reads a choice they never made, and the flow stops matching what the canvas shows.
   */
  it("leaves the empty option chosen for a block that names no bot, with several bots to choose from", () => {
    const form = inspector(conversation(null), [ASSISTANT, AFTER_HOURS]);
    expect(form).toContain(`<option value="" selected="">${noBotNamedLabel(2)}</option>`);
    expect(form).not.toContain(`<option value="${ASSISTANT.id}" selected="">`);
    expect(form).not.toContain(`<option value="${AFTER_HOURS.id}" selected="">`);
  });

  it("chooses the bot a block does name, which is the control for the case above", () => {
    const form = inspector(conversation(AFTER_HOURS.id), [ASSISTANT, AFTER_HOURS]);
    expect(form).toContain(`<option value="${AFTER_HOURS.id}" selected="">After hours</option>`);
    expect(form).not.toContain('<option value="" selected="">');
  });

  /** A bot that is gone stays chosen rather than being quietly repointed at a bot the flow does not name. */
  it("keeps a bot the organisation no longer has chosen, and does not spell its id out", () => {
    const form = inspector(conversation("00000000-0000-4000-8000-000000000000"), [ASSISTANT]);
    expect(form).toContain('<option value="00000000-0000-4000-8000-000000000000" selected="">');
    expect(form).toContain("a bot this organisation no longer has");
    expect(form).not.toContain(">00000000-0000-4000-8000-000000000000<");
  });

  it("sends an author to the voice bots page while the organisation has none", () => {
    const form = inspector(conversation(null), []);
    expect(form).toContain("No voice bots yet.");
    expect(form).toContain('href="/voice-bots"');
  });

  /**
   * With no bot of its own and one the operator provides, a block naming none reaches the operator's bot,
   * so the picker says so instead of sending the author away. The operator's bot is also an option of its
   * own, so a block can name it once the organisation has bots.
   */
  it("says a block naming no bot goes to the operator's bot while the organisation has none", () => {
    const form = inspector(conversation(null), [], "Receptionist");
    expect(form).toContain(`<option value="" selected="">${noBotNamedLabel(0, "Receptionist")}</option>`);
    expect(noBotNamedLabel(0, "Receptionist")).toBe(
      "Not set — the call goes to Receptionist, provided by the operator",
    );
    expect(form).not.toContain("No voice bots yet.");
    expect(form.match(/<option /g)?.length).toBe(2);
    // The control: an organisation with a bot of its own is told about its own, whatever the operator provides.
    expect(noBotNamedLabel(1, "Receptionist")).toBe(noBotNamedLabel(1));
    expect(noBotNamedLabel(2, "Receptionist")).toBe(noBotNamedLabel(2));
  });

  it("offers the operator's bot as an option of its own beside the organisation's, and stores the reserved value", () => {
    const form = inspector(conversation(null), [ASSISTANT, AFTER_HOURS], "Receptionist");
    expect(form).toContain(`<option value="${OPERATOR_VOICE_BOT}">${operatorBotLabel("Receptionist")}</option>`);
    expect(OPERATOR_VOICE_BOT).toBe("operator");
    // Naming it chooses it, and nothing else is chosen.
    const named = inspector(conversation(OPERATOR_VOICE_BOT), [ASSISTANT, AFTER_HOURS], "Receptionist");
    expect(named).toContain(`<option value="${OPERATOR_VOICE_BOT}" selected="">${operatorBotLabel("Receptionist")}</option>`);
    expect(named).not.toContain("no longer");
    // On the spoken menu and the prepare block too, which resolve the bot the same way.
    expect(inspector(spokenMenu(OPERATOR_VOICE_BOT), [ASSISTANT], "Receptionist")).toContain(
      `<option value="${OPERATOR_VOICE_BOT}" selected="">`,
    );
  });

  it("does not offer the operator's bot where the operator provides none, and says a block naming it has lost it", () => {
    // The control for the option above: without a provided bot there is no such option.
    const none = inspector(conversation(null), [ASSISTANT, AFTER_HOURS]);
    expect(none).not.toContain(`value="${OPERATOR_VOICE_BOT}"`);
    // A block that still names it stays chosen and says so, never repointed at another bot.
    const gone = inspector(conversation(OPERATOR_VOICE_BOT), [ASSISTANT, AFTER_HOURS]);
    expect(gone).toContain(`<option value="${OPERATOR_VOICE_BOT}" selected="">`);
    expect(gone).toContain("which the operator no longer provides");
  });

  it("labels the operator's bot on the block's card, by name and never by the reserved value", () => {
    const directory = directoryWith([ASSISTANT], "Receptionist");
    expect(blockTitle(conversation(OPERATOR_VOICE_BOT), directory)).toContain(operatorBotLabel("Receptionist"));
    expect(blockTitle(conversation(OPERATOR_VOICE_BOT), directoryWith([ASSISTANT]))).toContain("not provided");
    // The control: a block naming one of the organisation's bots reads as that bot.
    expect(blockTitle(conversation(ASSISTANT.id), directory)).toContain("Assistant");
  });

  it("is on the spoken menu as well as the conversation, because both hand the caller to a bot", () => {
    const form = inspector(spokenMenu(null), [ASSISTANT, AFTER_HOURS]);
    expect(form).toContain("Voice bot");
    expect(form).toContain(`<option value="" selected="">${noBotNamedLabel(2)}</option>`);
  });

  /**
   * The paragraph is a property of the block, not of the bot, so naming one must not change it. What it says
   * changed with siphon-sip 1.12.0 and siphon-rtp 0.10.0: it used to claim nothing could precede the bot and
   * nothing needing the audio back could follow it, and both of those are ordinary flows now. R14 — the bot
   * behind a greeting getting no barge-in, no VAD, no echo cancellation and the line's own sample rate — is
   * closed, and the server-side warning that said so is deleted, so this paragraph must not imply it either.
   */
  it("says the call is answered from here on, whichever bot is named", () => {
    for (const chosen of [null, ASSISTANT.id]) {
      const form = inspector(conversation(chosen), [ASSISTANT]);
      expect(form).toContain("The bot answers the call if nothing already has");
      expect(form).toContain("A greeting may play before it");
      // The two claims that are no longer true are gone rather than softened.
      expect(form).not.toContain("nothing can be played to the caller before it");
    }
  });
});

describe("a voice block on the canvas", () => {
  it("is titled by the bot's name, because an id tells an author nothing", () => {
    const directory = directoryWith([ASSISTANT, AFTER_HOURS]);
    expect(blockTitle(conversation(AFTER_HOURS.id), directory)).toBe("After hours");
    expect(blockTitle(spokenMenu(ASSISTANT.id), directory)).toBe("Assistant");
    expect(blockTitle(conversation(ASSISTANT.id), directory)).not.toContain(ASSISTANT.id);
  });

  it("says when no bot is named, and when the bot named is gone", () => {
    const directory = directoryWith([ASSISTANT]);
    expect(blockTitle(conversation(null), directory)).toBe("no bot named");
    expect(blockTitle(conversation("00000000-0000-4000-8000-000000000000"), directory)).toBe("a bot that is gone");
  });

  it("still says on its lines when there are no instructions, which the title used to carry", () => {
    const directory = directoryWith([ASSISTANT]);
    expect(blockParams({ ...conversation(ASSISTANT.id), instructions: "  " }, directory)).toEqual([
      "no instructions",
      "up to 300 s",
    ]);
    expect(blockParams(conversation(ASSISTANT.id), directory)).toEqual(["up to 300 s"]);
    expect(blockParams(spokenMenu(ASSISTANT.id), directory)).toEqual(["1 spoken options", "up to 120 s"]);
  });
});

describe("a prepare bot block", () => {
  const prepare = (chosen: string | null): Extract<Block, { type: "prepare_voice_bot" }> => ({
    type: "prepare_voice_bot",
    bot: chosen,
    max_wait_secs: 10,
  });

  it("starts naming no bot and waiting ten seconds", () => {
    expect(newBlock("prepare_voice_bot", {})).toEqual({ type: "prepare_voice_bot", bot: null, max_wait_secs: 10 });
  });

  it("offers the same bot picker a voice bot does, and a wait", () => {
    const form = inspector(prepare(null), [ASSISTANT, AFTER_HOURS]);
    expect(form).toContain("Assistant");
    expect(form).toContain("After hours");
    expect(form).toContain("Wait for the bot");
  });

  it("draws an output for a ready bot, one for a bot that gives a number, and each with a recording", () => {
    expect(ports(prepare(ASSISTANT.id))).toEqual(["ready", "ready_record", "dial", "dial_record", "unavailable"]);
  });

  it("says what the ready and record output is for, beside the wait", () => {
    expect(inspector(prepare(null), [ASSISTANT])).toContain("asks for the call to be recorded");
  });

  it("says what the dial outputs are for and which setting they need", () => {
    const form = inspector(prepare(null), [ASSISTANT]);
    expect(form).toContain("gives a number instead of taking the call");
    expect(form).toContain("must let the bot send a caller to any number");
  });

  it("is titled with the bot it names and summarised by how long it waits", () => {
    const directory = directoryWith([ASSISTANT, AFTER_HOURS]);
    expect(blockTitle(prepare(ASSISTANT.id), directory)).toBe("Assistant");
    expect(blockParams(prepare(ASSISTANT.id), directory)).toEqual(["waits up to 10 s"]);
  });
});

describe("a voice block over a pool of bots", () => {
  const pooled = (rule: "percentage" | "load"): Extract<Block, { type: "voice_bot" }> => ({
    ...conversation(null),
    pool: {
      rule,
      members: [
        { bot: ASSISTANT.id, weight: 70 },
        { bot: AFTER_HOURS.id, weight: 30, max_concurrent: 4 },
      ],
    },
  });

  it("shows each weight as its share of the total, adding up to a hundred", () => {
    expect(sharePercent([70, 30])).toEqual([70, 30]);
    expect(sharePercent([1, 1, 1])).toEqual([33, 33, 34]);
    expect(sharePercent([1, 3])).toEqual([25, 75]);
    expect(sharePercent([0, 0])).toEqual([0, 0]);
  });

  it("keeps the author inside the limits the validator publishes by", () => {
    const pool = pooled("percentage").pool!;
    expect(poolProblems(pool)).toEqual([]);
    expect(poolProblems(startPool(ASSISTANT.id))).toEqual(["choose a bot for every row"]);
    expect(poolProblems({ ...pool, members: pool.members.slice(0, 1) })).toEqual(["a pool needs at least 2 bots"]);
    expect(poolProblems(withMember(pool, 1, { bot: ASSISTANT.id, weight: 30 }))).toEqual(["a bot can be in the pool only once"]);
    expect(poolProblems(withMember(pool, 0, { bot: ASSISTANT.id, weight: 0 }))).toEqual(["a weight is a whole number from 1 to 1000"]);
    expect(poolProblems(withMember(pool, 0, { bot: ASSISTANT.id, weight: 1, max_concurrent: 0 }))).toEqual(["a maximum is a whole number from 1 to 10000"]);
  });

  it("will not add past ten bots or remove below two", () => {
    let pool = startPool(ASSISTANT.id);
    expect(withoutMember(pool, 0)).toBe(pool);
    for (let count = 0; count < 20; count += 1) pool = withAddedMember(pool);
    expect(pool.members).toHaveLength(MAX_POOL_MEMBERS);
    expect(withoutMember(pool, 0).members).toHaveLength(MAX_POOL_MEMBERS - 1);
  });

  it("starts from the bot the block named and leaves the second row empty", () => {
    expect(startPool(ASSISTANT.id).members).toEqual([
      { bot: ASSISTANT.id, weight: 1 },
      { bot: "", weight: 1 },
    ]);
    expect(startPool(null).members[0]).toEqual({ bot: "", weight: 1 });
  });

  it("draws the rows with their shares under the percentage rule, and none under least busy", () => {
    const bots = [ASSISTANT, AFTER_HOURS];
    const percentage = inspector(pooled("percentage"), bots);
    expect(percentage).toContain("70%");
    expect(percentage).toContain("30%");
    expect(percentage).toContain("Add a bot");
    const load = inspector(pooled("load"), bots);
    expect(load).not.toContain("70%");
    expect(load).toContain("fewest calls");
    // The control: a block naming one bot draws the single picker and no pool controls.
    const single = inspector(conversation(ASSISTANT.id), bots);
    expect(single).not.toContain("Add a bot");
    expect(single).toContain("Several bots");
  });

  it("says on the canvas how many bots and how the calls are split", () => {
    const directory = directoryWith([ASSISTANT, AFTER_HOURS]);
    expect(blockTitle(pooled("percentage"), directory)).toBe("2 bots");
    expect(blockParams(pooled("percentage"), directory)).toContain("split 70 / 30");
    expect(blockParams(pooled("load"), directory)).toContain("least busy first");
    // A block naming one bot is titled by the bot, as before.
    expect(blockTitle(conversation(ASSISTANT.id), directory)).toBe("Assistant");
  });

  it("keeps a block with no pool exactly as it was on the wire", () => {
    expect(JSON.stringify(conversation(ASSISTANT.id))).not.toContain("pool");
  });
});
