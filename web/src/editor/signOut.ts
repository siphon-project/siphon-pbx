// Signing out from the flow editor. The editor saves the draft a moment after each change, and nothing
// waits for that save when the editor goes away: a change made just before signing out would go with the
// session. So signing out saves it first, the way publishing does, while there is a session to save it with.

import { toastError } from "../components/Toasts";

/** Where the editor's draft stands when someone signs out. */
export interface DraftState {
  /** Changed since it was last saved. */
  dirty: boolean;
  /** A save is already on its way to the server. */
  saving: boolean;
  /** Saved somewhere else meanwhile: the server would refuse another save, and the editor already says
   *  the changes here are lost. */
  conflict: boolean;
}

/** Saves a changed draft that no save is carrying yet, then ends the session. A draft that could not be
 *  saved is reported, never a reason to keep the session. */
export async function endSessionSavingFirst(
  draft: DraftState,
  save: () => Promise<void>,
  end: () => Promise<unknown>,
): Promise<unknown> {
  if (draft.dirty && !draft.saving && !draft.conflict) {
    try {
      await save();
    } catch (error) {
      toastError(error);
    }
  }
  return end();
}
