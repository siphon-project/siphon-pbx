/** What the sign-in page says to a person whose open session the server stopped honouring. The server cannot tell
 *  the person which of its reasons it was (it expired, sat idle, or ended elsewhere), since the answer is the same
 *  401, so this does not guess at one. */
export const SESSION_ENDED = "Your session ended. Sign in again.";

/** Where a 401 on a request other than the session lookup itself leaves the app, and what to tell the person. The
 *  notice is only for somebody who was signed in: a 401 anywhere else (a page still loading, a sign-in form) is not a
 *  session that ended, and says nothing. */
export function afterSessionRefused(state: string): { state: "signed-out" | "operator-signed-out"; notice: string | null } {
  const operator = state === "operator" || state === "enrolment-operator";
  const user = state === "signed-in" || state === "enrolment-user";
  return {
    state: operator || state.startsWith("operator") ? "operator-signed-out" : "signed-out",
    notice: operator || user ? SESSION_ENDED : null,
  };
}
