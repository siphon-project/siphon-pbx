import type { CallForwarding, Extension } from "./api/types";

/** The longest and shortest an extension may ring before its no-answer forward is taken. */
export const NO_ANSWER_SECONDS = { min: 5, max: 180, standard: 20 } as const;

/** What a typed forward target is: an extension number, a number outside, nothing, or neither. */
export type TargetKind = "empty" | "extension" | "number" | "invalid";

/**
 * Tell a typed target apart the way the server does. An extension is 2 to 6 digits not starting with 0; a number
 * outside has a `+`, then 6 to 15 digits not starting with 0. The two cannot be mistaken for each other.
 */
export function targetKind(text: string): TargetKind {
  const typed = text.trim();
  if (typed === "") return "empty";
  if (/^[1-9][0-9]{1,5}$/.test(typed)) return "extension";
  if (/^\+[1-9][0-9]{5,14}$/.test(typed)) return "number";
  return "invalid";
}

/** A line saying what is wrong with a typed target, or null when it is fine or empty. */
export function targetProblem(text: string): string | null {
  return targetKind(text) === "invalid"
    ? "An extension number, or a number outside written with a + and its country code."
    : null;
}

/** The form the way the API takes it: empty text is no forward, and the text is trimmed. */
export function forwardingFromForm(form: {
  always: string;
  busy: string;
  noAnswer: string;
  noAnswerSeconds: number | null;
}): CallForwarding {
  const target = (text: string) => (text.trim() === "" ? null : text.trim());
  return {
    always: target(form.always),
    busy: target(form.busy),
    no_answer: target(form.noAnswer),
    no_answer_seconds: form.noAnswerSeconds ?? NO_ANSWER_SECONDS.standard,
  };
}

/** Whether the form can be sent: every target is empty or readable, and the time is in range. */
export function formProblem(form: { always: string; busy: string; noAnswer: string; noAnswerSeconds: number | null }): string | null {
  for (const text of [form.always, form.busy, form.noAnswer]) {
    const problem = targetProblem(text);
    if (problem) return problem;
  }
  const seconds = form.noAnswerSeconds;
  if (seconds !== null && (seconds < NO_ANSWER_SECONDS.min || seconds > NO_ANSWER_SECONDS.max)) {
    return `The no-answer time is ${NO_ANSWER_SECONDS.min} to ${NO_ANSWER_SECONDS.max} seconds.`;
  }
  return null;
}

/** What the extension list says about an extension that does not simply ring: do-not-disturb, or forwards. */
export function callHandlingLabels(extension: Pick<Extension, "do_not_disturb" | "forwarding">): {
  text: string;
  title: string;
  tone: "warn" | "idle";
}[] {
  const labels: { text: string; title: string; tone: "warn" | "idle" }[] = [];
  if (extension.do_not_disturb) {
    labels.push({
      text: "do not disturb",
      title: "Its phone is not rung. A call placed to it takes the flow's unavailable route, a direct dial goes to its mailbox.",
      tone: "warn",
    });
  }
  const { always, busy, no_answer } = extension.forwarding;
  const forwards = [
    always ? `every call to ${always}` : null,
    busy ? `when busy to ${busy}` : null,
    no_answer ? `on no answer to ${no_answer}` : null,
  ].filter((line): line is string => line !== null);
  if (forwards.length > 0) {
    labels.push({ text: "forwards", title: `Forwards ${forwards.join(", ")}.`, tone: "idle" });
  }
  return labels;
}
