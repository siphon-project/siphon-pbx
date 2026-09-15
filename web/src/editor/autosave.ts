// Saving the flow editor's draft as it is edited: a moment after the last change, one save at a time,
// each based on the revision the save before it made. A change made while a save is on its way is
// saved after that save, instead of reading as saved when it lands or going out alongside it with a
// revision the server is about to move past. No React and no clock of its own, so it runs under test
// on fake timers.

/** How long after the last change the draft is saved. */
export const AUTOSAVE_MS = 900;

/** What the editor shows about its draft. */
export interface AutosaveStatus {
  /** A change the server does not have yet. */
  unsaved: boolean;
  /** A save is on its way. */
  saving: boolean;
  /** The server refused a save's revision: the draft was saved elsewhere, and saving has stopped. */
  conflict: boolean;
}

/** What became of saving everything pending at once. */
export type FlushOutcome =
  | { result: "saved"; revision: number }
  | { result: "failed"; error: unknown }
  | { result: "conflict" }
  | { result: "discarded" };

export interface AutosaveOptions<Document, Saved> {
  /** Sends the document as based on `revision`. */
  save: (revision: number, document: Document) => Promise<Saved>;
  /** The revision the draft is at after the save that answered `saved`. */
  revisionOf: (saved: Saved) => number;
  /** Whether a save was refused because the draft moved past its revision. */
  isConflict: (error: unknown) => boolean;
  onSaved: (saved: Saved) => void;
  /** A save that failed for any reason other than a conflict. */
  onError: (error: unknown) => void;
}

export interface Autosave<Document> {
  /** The revision the draft was loaded at, which the first save is based on. */
  loaded(revision: number): void;
  /** The document as it is after a change; saved a moment after the last one. */
  change(document: Document): void;
  /** Saves what is pending now, after any save on its way, until the server has the last change. */
  flush(): Promise<FlushOutcome>;
  /** Drops what was not saved and stops saving, for a person who chose to go without it. */
  discard(): void;
  status(): AutosaveStatus;
  subscribe(listener: () => void): () => void;
}

/** One save as it ended, with how many changes had been made when it was sent. */
type Attempt = { carried: number } & ({ result: "saved" } | { result: "failed"; error: unknown } | { result: "conflict" });

export function createAutosave<Document, Saved>(options: AutosaveOptions<Document, Saved>): Autosave<Document> {
  let revision = 0;
  let latest: { document: Document } | null = null;
  // Changes are counted and each save carries the count it was sent at, so its answer can tell whether
  // anything changed after it went out.
  let changes = 0;
  let savedChanges = 0;
  let inFlight: Promise<Attempt> | null = null;
  let timer: ReturnType<typeof setTimeout> | null = null;
  let conflict = false;
  let discarded = false;
  let current: AutosaveStatus = { unsaved: false, saving: false, conflict: false };
  const listeners = new Set<() => void>();

  const notify = () => {
    const unsaved = !discarded && changes !== savedChanges;
    const saving = !discarded && inFlight !== null;
    if (unsaved === current.unsaved && saving === current.saving && conflict === current.conflict) return;
    current = { unsaved, saving, conflict };
    for (const listener of listeners) listener();
  };

  const stopWaiting = () => {
    if (timer !== null) clearTimeout(timer);
    timer = null;
  };

  const settle = (attempt: Attempt): Attempt => {
    inFlight = null;
    if (attempt.result === "conflict") {
      conflict = true;
      stopWaiting();
    } else if (attempt.result === "failed") {
      options.onError(attempt.error);
    }
    // A change made while this save was on its way goes now if its moment has passed; one still within
    // its moment goes when that ends.
    if (timer === null && changes > attempt.carried) send();
    notify();
    return attempt;
  };

  /** Sends the latest document, unless a save is on its way or there is nothing to send. */
  const send = (): Promise<Attempt> | null => {
    if (inFlight || conflict || discarded || !latest || changes === savedChanges) return null;
    const carried = changes;
    const basedOn = revision;
    const document = latest.document;
    const attempt = new Promise<Saved>((resolve) => resolve(options.save(basedOn, document))).then(
      (saved) => {
        revision = options.revisionOf(saved);
        savedChanges = carried;
        options.onSaved(saved);
        return settle({ carried, result: "saved" });
      },
      (error: unknown) =>
        settle(options.isConflict(error) ? { carried, result: "conflict" } : { carried, result: "failed", error }),
    );
    inFlight = attempt;
    notify();
    return attempt;
  };

  return {
    loaded(loadedRevision) {
      revision = loadedRevision;
    },

    change(document) {
      if (discarded) return;
      latest = { document };
      changes += 1;
      stopWaiting();
      if (!conflict) {
        timer = setTimeout(() => {
          timer = null;
          send();
        }, AUTOSAVE_MS);
      }
      notify();
    },

    async flush() {
      stopWaiting();
      for (;;) {
        if (discarded) return { result: "discarded" };
        if (conflict) return { result: "conflict" };
        const sending = inFlight ?? send();
        if (!sending) return { result: "saved", revision };
        const attempt = await sending;
        // A failed save that carried the last change is the answer. Trying it again is the person's call.
        if (attempt.result === "failed" && attempt.carried === changes) return { result: "failed", error: attempt.error };
      }
    },

    discard() {
      discarded = true;
      stopWaiting();
      notify();
    },

    status: () => current,

    subscribe(listener) {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
  };
}

/**
 * Leaves once the server has the last change. A save that fails keeps the person where they are, with the
 * change still there to try again, and hands back why. Under a conflict, or with the change dropped,
 * nothing here can be saved, so it leaves.
 */
export async function leave<Document>(autosave: Autosave<Document>, go: () => void): Promise<FlushOutcome> {
  const outcome = await autosave.flush();
  if (outcome.result !== "failed") go();
  return outcome;
}

/** Where the unload warning is asked for: the window, in the editor. */
export interface UnloadTarget {
  addEventListener(type: "beforeunload", listener: (event: BeforeUnloadEvent) => void): void;
  removeEventListener(type: "beforeunload", listener: (event: BeforeUnloadEvent) => void): void;
}

/**
 * Asks the browser to warn before the tab is closed or reloaded while a change is unsaved or a save is on
 * its way. Only then, because a page with an unload listener is kept out of the back-forward cache.
 * Returns what stops it.
 */
export function warnWhileUnsaved<Document>(autosave: Autosave<Document>, target: UnloadTarget): () => void {
  const warn = (event: BeforeUnloadEvent) => {
    event.preventDefault();
    // Older browsers warn only when a return value is set as well.
    event.returnValue = true;
  };
  let attached = false;
  const follow = () => {
    const { unsaved, saving } = autosave.status();
    const wanted = unsaved || saving;
    if (wanted === attached) return;
    attached = wanted;
    if (wanted) target.addEventListener("beforeunload", warn);
    else target.removeEventListener("beforeunload", warn);
  };
  const unsubscribe = autosave.subscribe(follow);
  follow();
  return () => {
    unsubscribe();
    if (attached) target.removeEventListener("beforeunload", warn);
    attached = false;
  };
}
