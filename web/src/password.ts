// The rule an account's new password is held to, the server's own (`password::check_strength`), so a
// form can say what is missing before anything is sent. The server checks it again either way.

/** The fewest characters a password may have. */
export const MIN_PASSWORD_CHARS = 12;

/** The rule as a password field's hint says it. */
export const PASSWORD_RULE = `At least ${MIN_PASSWORD_CHARS} characters.`;

/** Why a new password and its repeat cannot be sent yet, in the order to fix them; empty when they
 *  can. Characters are counted as the server counts them, not as UTF-16 units. */
export function newPasswordProblems(password: string, repeat: string): string[] {
  return [
    ...(Array.from(password).length >= MIN_PASSWORD_CHARS ? [] : [`The password needs at least ${MIN_PASSWORD_CHARS} characters.`]),
    ...(password === repeat ? [] : ["The passwords differ."]),
  ];
}

/** What a password change is typed as: the current password, and the new one twice. */
export interface PasswordChangeEntries {
  current: string;
  password: string;
  repeat: string;
}

/** Why a password change cannot be sent yet; empty when it can. */
export function passwordChangeProblems(entries: PasswordChangeEntries): string[] {
  return [
    ...(entries.current ? [] : ["Enter your current password."]),
    ...newPasswordProblems(entries.password, entries.repeat),
  ];
}
