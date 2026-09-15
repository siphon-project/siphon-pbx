import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { AUTOSAVE_MS, createAutosave, leave, type UnloadTarget, warnWhileUnsaved } from "./autosave";

interface Draft {
  name: string;
}

interface Stored {
  revision: number;
}

class Refused extends Error {
  readonly status: number;

  constructor(status: number) {
    super(`the save was refused (${status})`);
    this.status = status;
  }
}

/** A save the test answers when it chooses, from a server that takes a save only at its current revision. */
interface Sent {
  revision: number;
  draft: Draft;
  accept: () => void;
  refuse: (status: number) => void;
}

function editor() {
  const server = { revision: 7, draft: null as Draft | null };
  const sent: Sent[] = [];
  const saved: Stored[] = [];
  const errors: unknown[] = [];
  const autosave = createAutosave<Draft, Stored>({
    save: (revision, draft) =>
      new Promise<Stored>((resolve, reject) => {
        sent.push({
          revision,
          draft,
          accept: () => {
            if (revision !== server.revision) {
              reject(new Refused(409));
              return;
            }
            server.revision = revision + 1;
            server.draft = draft;
            resolve({ revision: server.revision });
          },
          refuse: (status) => reject(new Refused(status)),
        });
      }),
    revisionOf: (answer) => answer.revision,
    isConflict: (error) => error instanceof Refused && error.status === 409,
    onSaved: (answer) => saved.push(answer),
    onError: (error) => errors.push(error),
  });
  autosave.loaded(7);
  return { autosave, server, sent, saved, errors };
}

function sentAt(sent: Sent[], index: number): Sent {
  const save = sent[index];
  if (!save) throw new Error(`save ${index} was never sent (${sent.length} sent)`);
  return save;
}

/** Lets answered saves run their callbacks. */
const settle = () => vi.advanceTimersByTimeAsync(0);

beforeEach(() => {
  vi.useFakeTimers();
});

afterEach(() => {
  vi.useRealTimers();
});

describe("saving the draft as it is edited", () => {
  it("saves once, a moment after the last change, based on the revision it was loaded at", async () => {
    const { autosave, sent } = editor();
    autosave.change({ name: "Main" });
    await vi.advanceTimersByTimeAsync(AUTOSAVE_MS - 1);
    autosave.change({ name: "Main line" });
    await vi.advanceTimersByTimeAsync(AUTOSAVE_MS - 1);
    expect(sent).toHaveLength(0);

    await vi.advanceTimersByTimeAsync(1);
    expect(sent).toHaveLength(1);
    expect(sentAt(sent, 0)).toMatchObject({ revision: 7, draft: { name: "Main line" } });
  });

  it("saves a change made while a save is on its way after that save, and only then reads as saved", async () => {
    const { autosave, server, sent } = editor();
    autosave.change({ name: "Main" });
    await vi.advanceTimersByTimeAsync(AUTOSAVE_MS);
    expect(autosave.status()).toEqual({ unsaved: true, saving: true, conflict: false });

    autosave.change({ name: "Main line" });
    sentAt(sent, 0).accept();
    await settle();
    expect(server.draft).toEqual({ name: "Main" });
    expect(autosave.status()).toEqual({ unsaved: true, saving: false, conflict: false });

    await vi.advanceTimersByTimeAsync(AUTOSAVE_MS);
    expect(sentAt(sent, 1)).toMatchObject({ revision: 8, draft: { name: "Main line" } });
    sentAt(sent, 1).accept();
    await settle();
    expect(server.draft).toEqual({ name: "Main line" });
    expect(autosave.status()).toEqual({ unsaved: false, saving: false, conflict: false });
  });

  it("sends a change whose moment passed during a slow save once that save is answered, not alongside it", async () => {
    const { autosave, server, sent, errors } = editor();
    autosave.change({ name: "Main" });
    await vi.advanceTimersByTimeAsync(AUTOSAVE_MS);
    autosave.change({ name: "Main line" });
    await vi.advanceTimersByTimeAsync(AUTOSAVE_MS * 3);
    expect(sent).toHaveLength(1);

    sentAt(sent, 0).accept();
    await settle();
    expect(sent).toHaveLength(2);
    expect(sentAt(sent, 1)).toMatchObject({ revision: 8, draft: { name: "Main line" } });
    sentAt(sent, 1).accept();
    await settle();
    expect(server).toEqual({ revision: 9, draft: { name: "Main line" } });
    expect(autosave.status()).toEqual({ unsaved: false, saving: false, conflict: false });
    expect(errors).toEqual([]);
  });

  it("hands every answer to the editor, in the order the saves were made", async () => {
    const { autosave, sent, saved } = editor();
    autosave.change({ name: "Main" });
    await vi.advanceTimersByTimeAsync(AUTOSAVE_MS);
    autosave.change({ name: "Main line" });
    await vi.advanceTimersByTimeAsync(AUTOSAVE_MS);
    sentAt(sent, 0).accept();
    await settle();
    sentAt(sent, 1).accept();
    await settle();
    expect(saved).toEqual([{ revision: 8 }, { revision: 9 }]);
  });

  it("keeps a failed save unsaved, says why, and tries again with the next change", async () => {
    const { autosave, sent, errors } = editor();
    autosave.change({ name: "Main" });
    await vi.advanceTimersByTimeAsync(AUTOSAVE_MS);
    sentAt(sent, 0).refuse(503);
    await settle();
    expect(errors).toHaveLength(1);
    expect(autosave.status()).toEqual({ unsaved: true, saving: false, conflict: false });

    await vi.advanceTimersByTimeAsync(AUTOSAVE_MS * 5);
    expect(sent).toHaveLength(1);

    autosave.change({ name: "Main line" });
    await vi.advanceTimersByTimeAsync(AUTOSAVE_MS);
    expect(sentAt(sent, 1)).toMatchObject({ revision: 7, draft: { name: "Main line" } });
  });

  it("notifies the editor only when what it shows changes", async () => {
    const { autosave, sent } = editor();
    const notified = vi.fn();
    autosave.subscribe(notified);
    autosave.change({ name: "M" });
    autosave.change({ name: "Ma" });
    autosave.change({ name: "Main" });
    expect(notified).toHaveBeenCalledTimes(1);

    await vi.advanceTimersByTimeAsync(AUTOSAVE_MS);
    expect(notified).toHaveBeenCalledTimes(2);
    sentAt(sent, 0).accept();
    await settle();
    expect(notified).toHaveBeenCalledTimes(3);
    expect(autosave.status()).toBe(autosave.status());
  });
});

describe("a conflict", () => {
  it("stops saving and keeps the conflict when the server refuses the revision", async () => {
    const { autosave, sent, errors } = editor();
    autosave.change({ name: "Main" });
    await vi.advanceTimersByTimeAsync(AUTOSAVE_MS);
    sentAt(sent, 0).refuse(409);
    await settle();
    expect(autosave.status()).toEqual({ unsaved: true, saving: false, conflict: true });
    expect(errors).toEqual([]);

    autosave.change({ name: "Main line" });
    await vi.advanceTimersByTimeAsync(AUTOSAVE_MS * 5);
    expect(await autosave.flush()).toEqual({ result: "conflict" });
    expect(sent).toHaveLength(1);
    expect(autosave.status()).toEqual({ unsaved: true, saving: false, conflict: true });
  });

  it("is kept when a change made during a save arrives after another tab saved", async () => {
    const { autosave, server, sent } = editor();
    autosave.change({ name: "Main" });
    await vi.advanceTimersByTimeAsync(AUTOSAVE_MS);
    autosave.change({ name: "Main line" });
    sentAt(sent, 0).accept();
    await settle();

    server.revision = 20;
    await vi.advanceTimersByTimeAsync(AUTOSAVE_MS);
    sentAt(sent, 1).accept();
    await settle();
    expect(autosave.status().conflict).toBe(true);
    await vi.advanceTimersByTimeAsync(AUTOSAVE_MS * 5);
    expect(sent).toHaveLength(2);
  });
});

describe("saving at once, for publishing", () => {
  it("sends what is pending without waiting and gives the revision to publish", async () => {
    const { autosave, sent } = editor();
    autosave.change({ name: "Main" });
    const flushed = autosave.flush();
    await settle();
    expect(sent).toHaveLength(1);
    sentAt(sent, 0).accept();
    expect(await flushed).toEqual({ result: "saved", revision: 8 });

    await vi.advanceTimersByTimeAsync(AUTOSAVE_MS * 5);
    expect(sent).toHaveLength(1);
  });

  it("gives the revision as it is without saving when nothing is pending", async () => {
    const { autosave, sent } = editor();
    expect(await autosave.flush()).toEqual({ result: "saved", revision: 7 });
    expect(sent).toHaveLength(0);
  });
});

describe("leaving the editor", () => {
  it("saves a pending change first, then leaves", async () => {
    const { autosave, server, sent } = editor();
    const go = vi.fn();
    autosave.change({ name: "Main line" });
    const leaving = leave(autosave, go);
    await settle();
    expect(sent).toHaveLength(1);
    expect(go).not.toHaveBeenCalled();

    sentAt(sent, 0).accept();
    expect(await leaving).toEqual({ result: "saved", revision: 8 });
    expect(server.draft).toEqual({ name: "Main line" });
    expect(go).toHaveBeenCalledTimes(1);
  });

  it("leaves at once without saving when nothing is pending", async () => {
    const { autosave, sent } = editor();
    const go = vi.fn();
    autosave.change({ name: "Main" });
    await vi.advanceTimersByTimeAsync(AUTOSAVE_MS);
    sentAt(sent, 0).accept();
    await settle();

    await leave(autosave, go);
    expect(sent).toHaveLength(1);
    expect(go).toHaveBeenCalledTimes(1);
  });

  it("waits for a save on its way and for a change made during it", async () => {
    const { autosave, server, sent } = editor();
    const go = vi.fn();
    autosave.change({ name: "Main" });
    await vi.advanceTimersByTimeAsync(AUTOSAVE_MS);
    autosave.change({ name: "Main line" });
    const leaving = leave(autosave, go);

    sentAt(sent, 0).accept();
    await settle();
    expect(go).not.toHaveBeenCalled();
    expect(sentAt(sent, 1)).toMatchObject({ revision: 8, draft: { name: "Main line" } });

    sentAt(sent, 1).accept();
    await leaving;
    expect(server.draft).toEqual({ name: "Main line" });
    expect(go).toHaveBeenCalledTimes(1);
  });

  it("stays, with the change still unsaved, when the save fails", async () => {
    const { autosave, sent, errors } = editor();
    const go = vi.fn();
    autosave.change({ name: "Main" });
    const leaving = leave(autosave, go);
    await settle();
    sentAt(sent, 0).refuse(503);

    const outcome = await leaving;
    expect(outcome.result).toBe("failed");
    expect(go).not.toHaveBeenCalled();
    expect(errors).toHaveLength(1);
    expect(autosave.status().unsaved).toBe(true);
  });

  it("tries the failed save again when asked to leave again", async () => {
    const { autosave, sent } = editor();
    const go = vi.fn();
    autosave.change({ name: "Main" });
    await vi.advanceTimersByTimeAsync(AUTOSAVE_MS);
    sentAt(sent, 0).refuse(503);
    await settle();

    const leaving = leave(autosave, go);
    await settle();
    expect(sentAt(sent, 1)).toMatchObject({ revision: 7, draft: { name: "Main" } });
    sentAt(sent, 1).accept();
    await leaving;
    expect(go).toHaveBeenCalledTimes(1);
  });

  it("reports the failure of a save already on its way instead of sending the same change again", async () => {
    const { autosave, sent } = editor();
    const go = vi.fn();
    autosave.change({ name: "Main" });
    await vi.advanceTimersByTimeAsync(AUTOSAVE_MS);
    const leaving = leave(autosave, go);
    sentAt(sent, 0).refuse(503);

    expect((await leaving).result).toBe("failed");
    expect(sent).toHaveLength(1);
    expect(go).not.toHaveBeenCalled();
  });

  it("leaves under a conflict without saving, since the change cannot be saved from here", async () => {
    const { autosave, sent } = editor();
    const go = vi.fn();
    autosave.change({ name: "Main" });
    await vi.advanceTimersByTimeAsync(AUTOSAVE_MS);
    sentAt(sent, 0).refuse(409);
    await settle();

    expect(await leave(autosave, go)).toEqual({ result: "conflict" });
    expect(sent).toHaveLength(1);
    expect(go).toHaveBeenCalledTimes(1);
  });

  it("leaves without saving a change the person chose to drop", async () => {
    const { autosave, sent } = editor();
    const go = vi.fn();
    autosave.change({ name: "Main" });
    autosave.discard();

    expect(await leave(autosave, go)).toEqual({ result: "discarded" });
    await vi.advanceTimersByTimeAsync(AUTOSAVE_MS * 5);
    expect(sent).toHaveLength(0);
    expect(go).toHaveBeenCalledTimes(1);
    expect(autosave.status()).toEqual({ unsaved: false, saving: false, conflict: false });
  });
});

/** Stands in for the window: which unload listeners are attached right now. */
function unloadTarget() {
  const listeners = new Set<(event: BeforeUnloadEvent) => void>();
  const target: UnloadTarget = {
    addEventListener: (_type, listener) => listeners.add(listener),
    removeEventListener: (_type, listener) => listeners.delete(listener),
  };
  return { target, listeners };
}

describe("the warning on closing or reloading the tab", () => {
  it("is asked for exactly while a change is unsaved or a save is on its way", async () => {
    const { autosave, sent } = editor();
    const { target, listeners } = unloadTarget();
    warnWhileUnsaved(autosave, target);
    expect(listeners.size).toBe(0);

    autosave.change({ name: "Main" });
    expect(autosave.status()).toMatchObject({ unsaved: true, saving: false });
    expect(listeners.size).toBe(1);
    await vi.advanceTimersByTimeAsync(AUTOSAVE_MS);
    expect(autosave.status()).toMatchObject({ unsaved: true, saving: true });
    expect(listeners.size).toBe(1);

    sentAt(sent, 0).accept();
    await settle();
    expect(autosave.status()).toMatchObject({ unsaved: false, saving: false });
    expect(listeners.size).toBe(0);

    autosave.change({ name: "Main line" });
    await vi.advanceTimersByTimeAsync(AUTOSAVE_MS);
    sentAt(sent, 1).refuse(503);
    await settle();
    expect(autosave.status()).toMatchObject({ unsaved: true, saving: false });
    expect(listeners.size).toBe(1);

    const flushed = autosave.flush();
    await settle();
    expect(listeners.size).toBe(1);
    sentAt(sent, 2).accept();
    await flushed;
    expect(listeners.size).toBe(0);
  });

  it("asks the browser to warn when the tab is closed", () => {
    const { autosave } = editor();
    const { target, listeners } = unloadTarget();
    warnWhileUnsaved(autosave, target);
    autosave.change({ name: "Main" });

    const event = { preventDefault: vi.fn(), returnValue: undefined as unknown } as unknown as BeforeUnloadEvent;
    for (const listener of listeners) listener(event);
    expect(event.preventDefault).toHaveBeenCalled();
    expect(event.returnValue).toBe(true);
  });

  it("stays asked for under a conflict until the change is dropped", async () => {
    const { autosave, sent } = editor();
    const { target, listeners } = unloadTarget();
    warnWhileUnsaved(autosave, target);
    autosave.change({ name: "Main" });
    await vi.advanceTimersByTimeAsync(AUTOSAVE_MS);
    sentAt(sent, 0).refuse(409);
    await settle();
    expect(listeners.size).toBe(1);

    autosave.discard();
    expect(listeners.size).toBe(0);
  });

  it("is no longer asked for once stopped", () => {
    const { autosave } = editor();
    const { target, listeners } = unloadTarget();
    const stop = warnWhileUnsaved(autosave, target);
    autosave.change({ name: "Main" });
    expect(listeners.size).toBe(1);

    stop();
    expect(listeners.size).toBe(0);
    autosave.change({ name: "Main line" });
    expect(listeners.size).toBe(0);
  });
});
