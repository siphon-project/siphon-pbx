import { describe, expect, it } from "vitest";
import { ApiError } from "./api/client";
import fixture from "./api/transfer-destinations.fixture.json";
import type { Extension, QueueRecord, TransferDestination, TransferSettingsView } from "./api/types";
import {
  anyNumberRefused,
  describeModes,
  describeSubset,
  describeTarget,
  emptyTarget,
  kindOf,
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
