import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { createAutosave } from "./autosave";
import { endSessionSavingFirst } from "./signOut";

/** A draft the server saves at `revision` and answers with the next one, or refuses as `refusal` says. */
function editor(refusal: "none" | "conflict" | "failure" = "none") {
  const saved: string[] = [];
  let finish: () => void = () => {};
  const onError = vi.fn();
  const autosave = createAutosave<string, { revision: number }>({
    save: (revision, document) =>
      new Promise((resolve, reject) => {
        finish = () => {
          if (refusal === "conflict") reject(Object.assign(new Error("saved elsewhere"), { conflict: true }));
          else if (refusal === "failure") reject(new Error("siphon-pbx cannot be reached"));
          else {
            saved.push(document);
            resolve({ revision: revision + 1 });
          }
        };
      }),
    revisionOf: (answer) => answer.revision,
    isConflict: (error) => error instanceof Error && "conflict" in error,
    onSaved: () => {},
    onError,
  });
  autosave.loaded(1);
  return { autosave, saved, onError, finish: () => finish() };
}

describe("signing out from the flow editor", () => {
  beforeEach(() => {
    vi.useFakeTimers();
  });
  afterEach(() => {
    vi.useRealTimers();
  });

  it("ends the session only once the change the editor had not saved yet is saved", async () => {
    const { autosave, saved, finish } = editor();
    autosave.change("renamed");
    const end = vi.fn(async () => {});

    const signingOut = endSessionSavingFirst(() => autosave.flush(), end);
    await vi.advanceTimersByTimeAsync(0);
    expect(end).not.toHaveBeenCalled();

    finish();
    await signingOut;
    expect(saved).toEqual(["renamed"]);
    expect(end).toHaveBeenCalledTimes(1);
  });

  it("ends the session straight away when every change is saved", async () => {
    const { autosave, saved } = editor();
    const end = vi.fn(async () => {});
    await endSessionSavingFirst(() => autosave.flush(), end);
    expect(saved).toEqual([]);
    expect(end).toHaveBeenCalledTimes(1);
  });

  it("still ends the session when the save fails, and the failure is reported once, by the autosave", async () => {
    const { autosave, onError, finish } = editor("failure");
    autosave.change("renamed");
    const end = vi.fn(async () => {});

    const signingOut = endSessionSavingFirst(() => autosave.flush(), end);
    await vi.advanceTimersByTimeAsync(0);
    finish();
    await signingOut;
    expect(onError).toHaveBeenCalledTimes(1);
    expect(end).toHaveBeenCalledTimes(1);
  });

  it("still ends the session when the draft was saved somewhere else meanwhile", async () => {
    const { autosave, onError, finish } = editor("conflict");
    autosave.change("renamed");
    const end = vi.fn(async () => {});

    const signingOut = endSessionSavingFirst(() => autosave.flush(), end);
    await vi.advanceTimersByTimeAsync(0);
    finish();
    await signingOut;
    expect(autosave.status().conflict).toBe(true);
    expect(onError).not.toHaveBeenCalled();
    expect(end).toHaveBeenCalledTimes(1);
  });
});
