// Signing out from the flow editor. The editor saves the draft a moment after each change, and nothing
// waits for that save when the editor goes away: a change made just before signing out would go with the
// session. So signing out first saves what is pending, the way publishing does, while there is a session
// to save it with.

import type { FlushOutcome } from "./autosave";

/** Saves what the editor has not saved yet, then ends the session. A save that fails has already said why
 *  through the autosave, and a conflict shows its banner: neither is a reason to keep the session. */
export async function endSessionSavingFirst(
  flush: () => Promise<FlushOutcome>,
  end: () => Promise<unknown>,
): Promise<unknown> {
  await flush();
  return end();
}
