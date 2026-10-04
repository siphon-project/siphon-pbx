// The flow copilot, as a panel: the pure half, so it can be tested without rendering anything.
//
// **No disclosure sentence is written here.** What a drafting sends is a property of the code that sends
// it, so both sentences come from the server (`CopilotAvailability.sends` and
// `sends_without_the_directory`) and this module only chooses which of the two applies to the setting the
// administrator has picked. A sentence written in the browser would be a second copy, free to drift into
// the text-to-speech wording — which would be technically cheerful and useless, because generating a
// prompt sends one sentence somebody typed and this sends their extension numbers, trunk names and
// queues.
//
// **Nothing here publishes, and nothing here saves.** `applyDraft` hands the document to the editor as
// unsaved state, exactly as dragging a block does; the editor saves it through the ordinary draft route
// and publishing stays the button it already is. That is why there is no "accept and publish".

import type { CopilotAvailability, CopilotDraft, CopilotRequest, CopilotSharing, Validation } from "./api/types";

/** The panel's form. */
export interface CopilotForm {
  brief: string;
  sharing: CopilotSharing;
}

export function blankCopilotForm(): CopilotForm {
  // Sharing the directory is the default because it is the one that produces a flow an administrator can
  // publish without further work. The narrower choice is offered beside it, with its own sentence.
  return { brief: "", sharing: "the_directory" };
}

/** What a drafting under this form would send, in the server's own words. */
export function sendsFor(availability: CopilotAvailability, form: CopilotForm): string {
  return form.sharing === "the_directory"
    ? availability.sends
    : availability.sends_without_the_directory;
}

/** Why the form cannot be submitted, in a sentence an administrator can act on, or null when it can.
 *
 *  Checked in the order they would hit it: whether there is anything to draft with at all, then the
 *  description itself. */
export function copilotProblem(
  availability: CopilotAvailability,
  form: CopilotForm,
): string | null {
  if (!availability.available) {
    return (
      availability.unavailable_because ??
      "The copilot is not set up for this organisation."
    );
  }
  const brief = form.brief.trim();
  if (!brief) return "Describe what the calls should do.";
  if ([...brief].length > availability.max_brief_characters) {
    return `The description can be at most ${availability.max_brief_characters} characters.`;
  }
  return null;
}

/** The form as the server takes it. */
export function copilotRequest(form: CopilotForm): CopilotRequest {
  return { brief: form.brief.trim(), sharing: form.sharing };
}

/** Whether a flow may be published: no errors, warnings allowed.
 *
 *  The same rule the server's `Validation::is_publishable` applies, read off the issues the server sent
 *  rather than from a flag of its own — so the console cannot call a draft ready that the publish route
 *  then refuses. */
export function isPublishable(validation: Validation): boolean {
  return validation.issues.every((issue) => issue.severity === "warning");
}

/** What a draft needs from the administrator before it can be published. */
export interface DraftVerdict {
  /** The headline, which is the first thing read and so has to be the true one. */
  headline: string;
  /** What to do next, where there is something. */
  guidance: string | null;
  /** Whether the editor may offer the publish button for it. */
  publishable: boolean;
  /** How the headline should be styled: `ok`, `warn` or `crit`. */
  tone: "ok" | "warn" | "crit";
}

/** What to tell an administrator about a draft.
 *
 *  **A draft is never described as ready when the validator says otherwise.** The three cases are
 *  genuinely different and are not collapsed: it validates; it does not and the copilot stopped because
 *  the rest is the administrator's to fill in; it does not and the copilot ran out of attempts. The
 *  second is the ordinary outcome of drafting without the directory and is not a failure. */
export function draftVerdict(draft: CopilotDraft): DraftVerdict {
  const errors = draft.validation.issues.filter((issue) => issue.severity === "error");
  const warnings = draft.validation.issues.filter((issue) => issue.severity === "warning");
  if (errors.length === 0) {
    const headline =
      warnings.length === 0
        ? "This draft is ready to publish."
        : `This draft is ready to publish, with ${warnings.length === 1 ? "one thing" : `${warnings.length} things`} worth reading first.`;
    return {
      headline,
      guidance: null,
      publishable: true,
      tone: warnings.length === 0 ? "ok" : "warn",
    };
  }
  const count = errors.length === 1 ? "one thing" : `${errors.length} things`;
  if (draft.settled) {
    // The copilot stopped on purpose: these are the references it was deliberately not told.
    return {
      headline: `This draft needs ${count} from you before it can be published.`,
      guidance:
        "The copilot was not given this organisation's extensions, prompts or numbers, so it left placeholders. Open each block the checker lists and choose the real one.",
      publishable: false,
      tone: "warn",
    };
  }
  return {
    headline: `The copilot could not finish this draft: ${count} ${errors.length === 1 ? "is" : "are"} still wrong.`,
    guidance: `It asked the model ${draft.asked === 1 ? "once" : `${draft.asked} times`} and the draft still does not check out. The structure is usually worth keeping — fix the blocks the checker lists, or describe what you want differently and draft again.`,
    publishable: false,
    tone: "crit",
  };
}

/** What to say about the call the model proposed, which is the half that shows the flow working. */
export function demonstrationSummary(draft: CopilotDraft): string {
  if (!draft.demonstration) {
    return draft.demonstration_problem ?? "The draft was not run.";
  }
  const steps = draft.demonstration.path.length;
  return `Shown on one call: ${steps} ${steps === 1 ? "step" : "steps"}, ending ${draft.demonstration.outcome.outcome.replace(/_/g, " ")}.`;
}
