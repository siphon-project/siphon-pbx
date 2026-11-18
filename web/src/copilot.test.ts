import { describe, expect, it } from "vitest";

import type { CopilotAvailability, CopilotDraft, Issue, Simulation } from "./api/types";
import {
  blankCopilotForm,
  copilotProblem,
  copilotRequest,
  demonstrationSummary,
  draftVerdict,
  isPublishable,
  sendsFor,
} from "./copilot";

/** The shapes the server really sends, with the sentences it really sends them with. Kept verbatim so a
 *  wording change on the server that the browser silently relies on shows up here. */
const DIRECTORY_SENDS =
  "what you type in the copilot, and this organisation's own directory: its extension numbers and names, trunk names, prompt names, flow names, voicemail boxes, schedules, toggles and queues. That is configuration about a real business, not just a schema. No caller's audio, no transcript and no call detail — the copilot never reads a call.";
const NARROWER_SENDS =
  "what you type in the copilot, and nothing else. No extension number, trunk name, prompt name, flow name or queue of yours leaves this machine: the draft comes back naming placeholders, and you pick the real ones in the editor.";

function ready(): CopilotAvailability {
  return {
    available: true,
    model: { name: "Copilot", endpoint_host: "api.example.com" },
    sends: DIRECTORY_SENDS,
    sends_without_the_directory: NARROWER_SENDS,
    attempts: 3,
    max_brief_characters: 4000,
  };
}

function nothingConfigured(): CopilotAvailability {
  return {
    available: false,
    unavailable_because:
      "No model is set up for drafting call flows. Add one under AI providers, and this page will say what using it sends.",
    sends: DIRECTORY_SENDS,
    sends_without_the_directory: NARROWER_SENDS,
    attempts: 3,
    max_brief_characters: 4000,
  };
}

const error = (code: string): Issue => ({
  severity: "error",
  code,
  node: "reception",
  message: "something is wrong",
});

const warning = (code: string): Issue => ({
  severity: "warning",
  code,
  node: "message",
  message: "worth knowing",
});

function simulation(path: string[]): Simulation {
  return {
    start: "2026-09-16T08:00:00Z",
    time_zone: "Europe/Amsterdam",
    dialled_number: "+15550100",
    outcome: { outcome: "voicemail_left", mailbox: "vm-general", duration_ms: 4200 },
    duration_ms: 9000,
    path,
    trace: [],
    commands: [],
    queue_actions: [],
    validation: { issues: [] },
  };
}

function draft(overrides: Partial<CopilotDraft> = {}): CopilotDraft {
  return {
    flow: { name: "Main line", nodes: [], edges: [] },
    validation: { issues: [] },
    notes: "A call rings reception.",
    asked: 1,
    settled: true,
    sends: DIRECTORY_SENDS,
    demonstration: simulation(["arrives", "reception", "message"]),
    ...overrides,
  };
}

describe("what the copilot says it sends", () => {
  it("prints the server's sentence for the setting chosen, and never one of its own", () => {
    const availability = ready();
    expect(sendsFor(availability, { brief: "x", sharing: "the_directory" })).toBe(DIRECTORY_SENDS);
    expect(sendsFor(availability, { brief: "x", sharing: "the_flow_language_only" })).toBe(
      NARROWER_SENDS,
    );
    // Both sentences are the server's, byte for byte. If this module ever wrote one of its own this
    // comparison is what would catch it.
    expect(sendsFor(availability, blankCopilotForm())).toBe(availability.sends);
  });

  it("says the organisation's own data goes out, and does not borrow the prompt wording", () => {
    // The disclosure requirement as a test rather than as a comment. Generating a prompt sends one
    // sentence an administrator typed; this sends their extension numbers and trunk names. A wording
    // that covered both would read fine on the page and mislead.
    expect(DIRECTORY_SENDS).toContain("extension numbers");
    expect(DIRECTORY_SENDS).toContain("trunk names");
    expect(DIRECTORY_SENDS).toContain("never reads a call");
    expect(DIRECTORY_SENDS).not.toContain("No caller's audio, no call detail and no phone numbers");
    // And the narrower one has to promise the thing the wider one cannot.
    expect(NARROWER_SENDS).toContain("nothing else");
    expect(NARROWER_SENDS).toContain("placeholders");
    expect(NARROWER_SENDS).not.toBe(DIRECTORY_SENDS);
  });

  it("defaults to sharing the directory, because that is the draft that can be published", () => {
    expect(blankCopilotForm().sharing).toBe("the_directory");
    expect(copilotRequest({ brief: "  Ring reception.  ", sharing: "the_directory" })).toEqual({
      brief: "Ring reception.",
      sharing: "the_directory",
    });
  });
});

describe("whether the panel can be used", () => {
  it("is absent rather than broken with nothing set up, and says why", () => {
    const problem = copilotProblem(nothingConfigured(), {
      brief: "Ring reception.",
      sharing: "the_directory",
    });
    expect(problem).toContain("AI providers");
    // The positive control, in the same test: the identical form IS usable once a model is set up, so
    // the refusal above is about having none rather than about the description.
    expect(
      copilotProblem(ready(), { brief: "Ring reception.", sharing: "the_directory" }),
    ).toBeNull();
  });

  it("needs a description, and counts characters the way the server does", () => {
    expect(copilotProblem(ready(), { brief: "   ", sharing: "the_directory" })).toContain(
      "Describe what",
    );
    const availability = ready();
    const tooLong = "x".repeat(availability.max_brief_characters + 1);
    expect(copilotProblem(availability, { brief: tooLong, sharing: "the_directory" })).toContain(
      "4000",
    );
    // Exactly at the ceiling is allowed, which is the boundary the server allows too.
    expect(
      copilotProblem(availability, {
        brief: "x".repeat(availability.max_brief_characters),
        sharing: "the_directory",
      }),
    ).toBeNull();
  });
});

describe("what a draft is said to be", () => {
  it("calls a clean draft ready, and a warning does not stop it", () => {
    const clean = draftVerdict(draft());
    expect(clean.publishable).toBe(true);
    expect(clean.tone).toBe("ok");
    expect(clean.headline).toContain("ready to publish");

    const warned = draftVerdict(
      draft({ validation: { issues: [warning("no_extension_mailbox")] } }),
    );
    expect(warned.publishable).toBe(true);
    expect(warned.tone).toBe("warn");
    expect(warned.headline).toContain("ready to publish");
    expect(warned.headline).toContain("one thing");
  });

  it("never calls a draft with errors ready, however the copilot stopped", () => {
    // The two ways a draft can have errors read differently on purpose, and neither reads as ready.
    const placeholders = draftVerdict(
      draft({
        settled: true,
        validation: { issues: [error("unknown_extension"), error("no_numbers")] },
      }),
    );
    expect(placeholders.publishable).toBe(false);
    expect(placeholders.headline).toContain("needs 2 things from you");
    expect(placeholders.guidance).toContain("placeholders");
    expect(placeholders.tone).toBe("warn");

    const gaveUp = draftVerdict(
      draft({ settled: false, asked: 3, validation: { issues: [error("unconnected_port")] } }),
    );
    expect(gaveUp.publishable).toBe(false);
    expect(gaveUp.headline).toContain("could not finish");
    expect(gaveUp.guidance).toContain("3 times");
    expect(gaveUp.tone).toBe("crit");

    // The two are not the same thing to show somebody, so they must not read the same.
    expect(gaveUp.headline).not.toBe(placeholders.headline);
  });

  it("reads publishability off the issues, the same rule the server publishes by", () => {
    expect(isPublishable({ issues: [] })).toBe(true);
    expect(isPublishable({ issues: [warning("no_dialling_plan")] })).toBe(true);
    expect(isPublishable({ issues: [error("unconnected_port")] })).toBe(false);
    expect(isPublishable({ issues: [warning("no_voice_bot"), error("no_entry")] })).toBe(false);
    // And the verdict agrees with it, rather than deciding separately.
    for (const issues of [
      [],
      [warning("no_dialling_plan")],
      [error("unconnected_port")],
      [warning("no_voice_bot"), error("no_entry")],
    ]) {
      expect(draftVerdict(draft({ validation: { issues } })).publishable).toBe(
        isPublishable({ issues }),
      );
    }
  });
});

describe("the call that shows the draft working", () => {
  it("summarises the path the simulator took", () => {
    const summary = demonstrationSummary(draft());
    expect(summary).toContain("3 steps");
    expect(summary).toContain("voicemail left");
  });

  it("says why there is none rather than showing an empty pane", () => {
    expect(
      demonstrationSummary(
        draft({
          demonstration: undefined,
          demonstration_problem: "The draft has errors, so there is nothing to demonstrate yet.",
        }),
      ),
    ).toContain("errors");
    // And never claims a call was run when the server said nothing about one.
    expect(demonstrationSummary(draft({ demonstration: undefined }))).toBe("The draft was not run.");
  });
});
