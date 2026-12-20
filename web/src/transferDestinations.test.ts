import { describe, expect, it } from "vitest";
import { ApiError } from "./api/client";
import callerIdFixture from "./api/transfer-caller-id.fixture.json";
import breakoutFixture from "./api/transfer-breakout-key.fixture.json";
import fixture from "./api/transfer-destinations.fixture.json";
import type { Extension, QueueRecord, TransferDestination, TransferSettingsView } from "./api/types";
import {
  BREAKOUT_KEYS,
  anyNumberRefused,
  breakoutKeyApplies,
  callerIdApplies,
  callerIdKind,
  describeBreakoutKey,
  describeCallerId,
  describeModes,
  describeSubset,
  describeTarget,
  emptyTarget,
  kindOf,
  settled,
  withBreakoutKey,
  withCallerIdKind,
  withMode,
  withSubset,
} from "./transferDestinations";

// Written by the API's own test from what it answered (crates/siphon-pbx-api/tests/api.rs), so a field renamed
// on one side fails here rather than leaving the settings card reading nothing.
const settings = fixture.settings as TransferSettingsView;
const forbidden = fixture.forbidden as TransferSettingsView;
const refused = fixture.refused as { status: number; error: { code: string; message: string } };

const extensions = [
  { number: "201", name: "Alex Morgan" },
  { number: "202", name: "Robin Hale" },
] as Extension[];
const queues = [{ id: "11111111-1111-4111-8111-111111111111", name: "Sales" }] as QueueRecord[];

describe("an organisation's transfer destinations", () => {
  it("reads the settings the server answered, in the order they were listed", () => {
    expect(settings.destinations.map((destination) => destination.name)).toEqual(["sales", "support", "desks"]);
    expect(settings.allow_any_number).toBe(true);
    expect(settings.any_number_permitted).toBe(true);
    expect(forbidden.any_number_permitted).toBe(false);
  });

  it("says where each kind of target leads, by the organisation's own names", () => {
    const [sales, support, desks] = settings.destinations as [
      TransferDestination,
      TransferDestination,
      TransferDestination,
    ];
    expect(kindOf(sales.target)).toBe("number");
    expect(describeTarget(sales.target, extensions, queues)).toBe("The number +15550188");
    expect(describeTarget(support.target, extensions, queues)).toBe("Extension 201 (Alex Morgan)");
    expect(describeTarget(desks.target, extensions, queues)).toBe(
      "Extensions 201 (Alex Morgan), 202 (Robin Hale), together",
    );
    expect(describeTarget({ queue: "11111111-1111-4111-8111-111111111111" }, extensions, queues)).toBe("Queue Sales");
    // An extension the page does not know is shown by its number rather than dropped.
    expect(describeTarget({ extension: "999" }, extensions, queues)).toBe("Extension 999");
    for (const kind of ["extension", "number", "ring_group", "queue"] as const) {
      expect(kindOf(emptyTarget(kind))).toBe(kind);
    }
  });

  it("keeps modes in the server's order whichever is ticked first", () => {
    const support = settings.destinations.find((destination) => destination.name === "support");
    expect(support?.modes).toEqual(["cold", "warm"]);
    expect(describeModes(support?.modes ?? [])).toBe("cold, warm");
    expect(withMode(["refer"], "cold", true)).toEqual(["cold", "refer"]);
    expect(withMode(["cold", "refer"], "cold", false)).toEqual(["refer"]);
  });

  it("recognises the operator's refusal of any number, and nothing else as it", () => {
    expect(refused.status).toBe(409);
    expect(anyNumberRefused(new ApiError(refused.status, refused.error.code, refused.error.message, refused))).toBe(true);
    expect(anyNumberRefused(new ApiError(409, "conflict", "still named by a flow", null))).toBe(false);
  });

  it("narrows a voice block to some destinations and says what that means", () => {
    const all = settings.destinations.map((destination) => destination.name);
    expect(describeSubset(undefined, all)).toBe("The bot is told every one of the organisation's transfer destinations.");
    const narrowed = withSubset(undefined, "sales", false, all);
    expect(narrowed).toEqual(["support", "desks"]);
    expect(describeSubset(narrowed, all)).toBe("The bot is told 2 of the organisation's 3 transfer destinations.");
    expect(withSubset(narrowed, "sales", true, all)).toEqual(all);
    expect(describeSubset([], all)).toBe("The bot is told none of the organisation's transfer destinations.");
    expect(describeSubset(undefined, [])).toBe("This organisation has no transfer destinations, so the bot is told none.");
  });
});

describe("the caller ID a transfer destination presents", () => {
  // Read from what the API answered for a destination of each kind (and one with none).
  const written = (callerIdFixture.settings as TransferSettingsView).destinations;
  const named = (name: string) => written.find((destination) => destination.name === name) as TransferDestination;

  it("reads each kind the server answered, and none where it was left out", () => {
    expect(named("sales").caller_id).toEqual({ kind: "number", number: "+15550100" });
    expect(named("partner").caller_id).toEqual({ kind: "caller" });
    expect(named("accounts").caller_id).toEqual({ kind: "withheld" });
    expect("caller_id" in named("support")).toBe(false);
    expect(written.map((destination) => callerIdKind(destination))).toEqual(["number", "caller", "withheld", "flow"]);
    expect(describeCallerId(named("sales").caller_id)).toBe("The number +15550100");
    expect(describeCallerId(named("partner").caller_id)).toBe("The original caller's number");
    expect(describeCallerId(named("accounts").caller_id)).toBe("Anonymous");
    expect(describeCallerId(undefined)).toBe("As the outbound flow decides");
  });

  it("offers a caller ID to a number reached cold or warm and to nothing else", () => {
    expect(callerIdApplies(named("sales"))).toBe(true);
    expect(callerIdApplies(named("accounts"))).toBe(true);
    // An extension is internal, and a number reached only by refer is placed by the caller's own side.
    expect(callerIdApplies(named("support"))).toBe(false);
    expect(callerIdApplies({ ...named("sales"), modes: ["refer"] })).toBe(false);
    // The control: refer beside cold still applies, as the server takes it.
    expect(callerIdApplies({ ...named("sales"), modes: ["cold", "refer"] })).toBe(true);
  });

  it("drops a caller ID the destination can no longer present, so the server is never sent one it refuses", () => {
    const sales = named("sales");
    expect(settled(sales)).toBe(sales);
    expect("caller_id" in settled({ ...sales, target: { extension: "201" } })).toBe(false);
    expect("caller_id" in settled({ ...sales, modes: ["refer"] })).toBe(false);
    // The control: a destination with none is returned untouched.
    const plain = named("support");
    expect(settled(plain)).toBe(plain);
  });

  it("changes kind, keeping the number typed and removing the setting for the outbound flow", () => {
    const sales = named("sales");
    expect(withCallerIdKind(sales, "withheld").caller_id).toEqual({ kind: "withheld" });
    expect(withCallerIdKind(sales, "caller").caller_id).toEqual({ kind: "caller" });
    expect(withCallerIdKind(sales, "number").caller_id).toEqual({ kind: "number", number: "+15550100" });
    expect(withCallerIdKind(named("partner"), "number").caller_id).toEqual({ kind: "number", number: "" });
    expect("caller_id" in withCallerIdKind(sales, "flow")).toBe(false);
  });
});

describe("the key a caller presses to leave a queue a bot sent them to", () => {
  // Read from what the API answered for a queue destination with a key and one without.
  const written = (breakoutFixture.settings as TransferSettingsView).destinations;
  const named = (name: string) => written.find((destination) => destination.name === name) as TransferDestination;

  it("reads the key the server answered, and none where it was left out", () => {
    expect(named("sales").breakout_key).toBe("9");
    expect("breakout_key" in named("support")).toBe(false);
    expect(describeBreakoutKey(named("sales").breakout_key)).toBe("Pressing 9 takes the caller back to the bot");
    expect(describeBreakoutKey(undefined)).toBe("No key: the caller waits for an agent or the queue's own failover");
  });

  it("offers every key a phone has, and the server's own list is what it is checked against", () => {
    expect(BREAKOUT_KEYS).toEqual(["0", "1", "2", "3", "4", "5", "6", "7", "8", "9", "*", "#"]);
  });

  it("offers a key to a queue and to nothing else", () => {
    expect(breakoutKeyApplies(named("sales"))).toBe(true);
    for (const target of [{ extension: "201" }, { number: "+15550188" }, { ring_group: ["201", "202"] }]) {
      expect(breakoutKeyApplies({ target })).toBe(false);
    }
  });

  it("sets a key, and removes the setting for none", () => {
    const support = named("support");
    expect(withBreakoutKey(support, "#").breakout_key).toBe("#");
    expect("breakout_key" in withBreakoutKey(named("sales"), "")).toBe(false);
  });

  it("drops a key the destination can no longer have, so the server is never sent one it refuses", () => {
    const sales = named("sales");
    expect(settled(sales)).toBe(sales);
    expect("breakout_key" in settled({ ...sales, target: { number: "+15550188" } })).toBe(false);
    // The control: a queue destination with none is returned untouched.
    const plain = named("support");
    expect(settled(plain)).toBe(plain);
  });
});
