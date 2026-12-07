// Where an account stands against a required second factor, and what the console says about it: which screen
// a session gets, the notice while there is grace left, the organisation's policy card, and each person's
// factor in the users list. Decisions only; the screens render them.

import { ApiError } from "./api/client";
import type { OrganisationUser, SecondFactorPolicy, SecondFactorRequirement } from "./api/types";
import { day } from "./format";

const DAY_MS = 86_400_000;

/** The session may reach nothing but enrolling: the app must not load, since every call it makes is refused. */
export function mustEnrol(requirement: SecondFactorRequirement | null | undefined): boolean {
  return requirement?.standing === "enrolment_only";
}

/** Whole days from `now` to `deadline`, rounded up so the last day still reads as one day; 0 once it is past
 *  and null for a date that is not one. */
export function daysLeft(deadline: string, now: number = Date.now()): number | null {
  const then = Date.parse(deadline);
  if (Number.isNaN(then)) return null;
  return Math.max(0, Math.ceil((then - now) / DAY_MS));
}

/** The notice shown while an account that must have a second factor still has its grace; null in every other
 *  standing, and when the server named no deadline. */
export function graceNotice(requirement: SecondFactorRequirement | null | undefined, now: number = Date.now()): string | null {
  if (requirement?.standing !== "grace" || !requirement.deadline) return null;
  const left = daysLeft(requirement.deadline, now);
  const when = left === null ? requirement.deadline : day(requirement.deadline);
  const remaining = left === null ? "" : left === 0 ? " That is today." : left === 1 ? " That is 1 day away." : ` That is ${left} days away.`;
  return `Two-step sign-in is required. Set up an authenticator app or a passkey by ${when}, or this account can do nothing else.${remaining}`;
}

/** Who a restricted session belongs to, for the enrolment screen's wording. */
export type Subject = "organisation" | "operator";

/** Why the enrolment screen is the only thing there is. */
export function enrolmentReason(subject: Subject): string {
  return subject === "operator"
    ? "This PBX requires every operator to sign in in two steps, and the time to set it up has run out. Set up an authenticator app or a passkey to carry on."
    : "Your organisation requires two-step sign-in, and the time to set it up has run out. Set up an authenticator app or a passkey to carry on.";
}

/** What a refusal to remove the last second factor says: the server's reason, capitalised, then what to do
 *  instead. Null for any other failure, which keeps its own message. */
export function factorRefusal(failure: unknown): string | null {
  if (!(failure instanceof ApiError) || failure.status !== 409 || failure.code !== "second_factor_required") return null;
  const reason = failure.message.replace(/[.\s]+$/, "");
  const sentence = reason.charAt(0).toUpperCase() + reason.slice(1);
  return `${sentence}. Add the other kind of second factor first, then remove this one.`;
}

/** What a person's second factor is, for the users list. */
export interface FactorSummary {
  label: string;
  tone: "ok" | "idle";
}

export function factorSummary(user: Pick<OrganisationUser, "second_factor" | "passkeys">): FactorSummary {
  const parts: string[] = [];
  if (user.second_factor) parts.push("Authenticator app");
  if (user.passkeys > 0) parts.push(user.passkeys === 1 ? "1 passkey" : `${user.passkeys} passkeys`);
  return parts.length ? { label: parts.join(", "), tone: "ok" } : { label: "None", tone: "idle" };
}

/** The policy card: whether the switch can be turned, and what the card says about it. */
export interface PolicyView {
  on: boolean;
  /** The switch cannot be turned: the deployment requires it of every organisation. */
  locked: boolean;
  note: string;
  graceNote: string;
}

export function policyView(policy: SecondFactorPolicy): PolicyView {
  const grace =
    policy.grace_days === 0
      ? "There is no grace: anybody without one can only set one up, from their next request."
      : policy.grace_days === 1
        ? "Anybody without one has 1 day to set one up, then can only do that."
        : `Anybody without one has ${policy.grace_days} days to set one up, then can only do that.`;
  return {
    on: policy.required,
    locked: policy.required_by_deployment,
    note: policy.required_by_deployment
      ? "This PBX requires two-step sign-in of every organisation, so it cannot be turned off here."
      : policy.required
        ? "Everybody in this organisation needs an authenticator app or a passkey. A sign-in through your identity provider is not asked for one."
        : "Ask everybody in this organisation to set up an authenticator app or a passkey.",
    graceNote: grace,
  };
}

/** What turning the requirement on or off was refused with, in words; null for any other failure. */
export function policyRefusal(failure: unknown): { message: string; enrolFirst: boolean } | null {
  if (!(failure instanceof ApiError) || failure.status !== 409) return null;
  if (failure.code === "enrol_first") {
    return {
      message: "Set up an authenticator app or a passkey for your own account first. Requiring it of the organisation would otherwise leave your own session able to do nothing else.",
      enrolFirst: true,
    };
  }
  if (failure.code === "second_factor_required") {
    return { message: "This PBX requires two-step sign-in of every organisation, so it cannot be turned off here.", enrolFirst: false };
  }
  return null;
}
