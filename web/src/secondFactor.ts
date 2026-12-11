// Two-step sign-in: what a form can tell before anything is sent, and what an answer means for it. The
// server checks every code and password again either way.

import { ApiError } from "./api/client";
import type { SecondFactorAsked, SecondStep } from "./api/types";

/** What a code field says until it holds a code. */
export const CODE_PROBLEM = "Enter the six-digit code from your authenticator app.";
/** What a recovery code field says until it holds one. */
export const RECOVERY_CODE_PROBLEM = "A recovery code is sixteen letters and digits, such as 0a1b-2c3d-4e5f-6a7b.";
/** What a password field says while it is empty. */
export const PASSWORD_PROBLEM = "Enter your password.";

/** The secret key in groups of four, the way it is easiest to read and type into an app. */
export function groupedSecret(secret: string): string {
  return secret.match(/.{1,4}/g)?.join(" ") ?? "";
}

/** Why a code cannot be sent yet; null when it can. Spaces between the digits are allowed. */
export function codeProblem(typed: string): string | null {
  return /^[0-9]{6}$/.test(typed.replace(/\s/g, "")) ? null : CODE_PROBLEM;
}

/** Why a recovery code cannot be sent yet; null when it can. Dashes, spaces and capitals are allowed. */
export function recoveryCodeProblem(typed: string): string | null {
  return /^[0-9a-f]{16}$/i.test(typed.replace(/[\s-]/g, "")) ? null : RECOVERY_CODE_PROBLEM;
}

/** Why a change that needs the password cannot be sent yet; null when it can. */
export function passwordProblem(password: string): string | null {
  return password ? null : PASSWORD_PROBLEM;
}

/** Whether a sign-in's answer asks for a second step, rather than saying who signed in. Both carry a
 *  `second_factor`: a signed-in answer says where the session stands against a requirement, so only a pending
 *  sign-in inside it is a request for a code. */
export function isSecondFactorAsked<T extends object>(answer: T | SecondFactorAsked): answer is SecondFactorAsked {
  const asked = (answer as { second_factor?: unknown }).second_factor;
  return typeof asked === "object" && asked !== null && "pending" in asked;
}

/** Which kind of code completes a sign-in. */
export type SecondStepMethod = "code" | "recovery";

/** What a second step sends: the code without its spaces, or the recovery code trimmed. */
export function secondStep(method: SecondStepMethod, typed: string): SecondStep {
  return method === "code" ? { code: typed.replace(/\s/g, "") } : { recovery_code: typed.trim() };
}

/** A wait in seconds as the sign-in form says it: whole minutes, rounded up. */
export function tryAgainIn(seconds: number): string {
  const minutes = Math.max(1, Math.ceil(seconds / 60));
  return minutes === 1 ? "Try again in a minute." : `Try again in ${minutes} minutes.`;
}

/** What becomes of the sign-in form after a second step failed: back to the password when the pending
 *  sign-in is gone (expired, too many wrong codes, or the account locked), another try otherwise, with what
 *  went wrong said either way, and after a lock when to try again. */
export function afterSecondStepFailed(failure: unknown): { startOver: boolean; message: string } {
  if (failure instanceof ApiError && failure.code === "second_factor_locked") {
    return {
      startOver: true,
      message:
        failure.retryAfterSeconds === null
          ? failure.message
          : `Too many wrong codes in a row. ${tryAgainIn(failure.retryAfterSeconds)}`,
    };
  }
  return {
    startOver: failure instanceof ApiError && failure.code === "sign_in_again",
    message: failure instanceof Error ? failure.message : String(failure),
  };
}

/** How many recovery codes are left, in words. */
export function recoveryCodesLeft(count: number): string {
  if (count === 0) return "No recovery codes left";
  return count === 1 ? "1 recovery code left" : `${count} recovery codes left`;
}
