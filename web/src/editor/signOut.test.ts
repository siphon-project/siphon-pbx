import { beforeEach, describe, expect, it, vi } from "vitest";
import { toastError } from "../components/Toasts";
import { endSessionSavingFirst } from "./signOut";

vi.mock("../components/Toasts", () => ({ toastError: vi.fn() }));

const everythingSaved = { dirty: false, saving: false, conflict: false };

describe("signing out from the flow editor", () => {
  beforeEach(() => {
    vi.mocked(toastError).mockClear();
  });

  it("ends the session only once a draft with unsaved changes is saved", async () => {
    let finishSaving: () => void = () => {};
    const save = vi.fn(
      () =>
        new Promise<void>((resolve) => {
          finishSaving = () => resolve();
        }),
    );
    const end = vi.fn(async () => {});

    const signingOut = endSessionSavingFirst({ ...everythingSaved, dirty: true }, save, end);
    await Promise.resolve();
    expect(save).toHaveBeenCalledTimes(1);
    expect(end).not.toHaveBeenCalled();

    finishSaving();
    await signingOut;
    expect(end).toHaveBeenCalledTimes(1);
  });

  it("ends the session straight away when every change is saved", async () => {
    const save = vi.fn(async () => {});
    const end = vi.fn(async () => {});
    await endSessionSavingFirst(everythingSaved, save, end);
    expect(save).not.toHaveBeenCalled();
    expect(end).toHaveBeenCalledTimes(1);
  });

  it("does not send a second save while one is already on its way", async () => {
    const save = vi.fn(async () => {});
    const end = vi.fn(async () => {});
    await endSessionSavingFirst({ dirty: true, saving: true, conflict: false }, save, end);
    expect(save).not.toHaveBeenCalled();
    expect(end).toHaveBeenCalledTimes(1);
  });

  it("does not save a draft that was saved somewhere else meanwhile", async () => {
    const save = vi.fn(async () => {});
    const end = vi.fn(async () => {});
    await endSessionSavingFirst({ dirty: true, saving: false, conflict: true }, save, end);
    expect(save).not.toHaveBeenCalled();
    expect(end).toHaveBeenCalledTimes(1);
  });

  it("reports a draft that could not be saved and still ends the session", async () => {
    const failure = new Error("siphon-pbx cannot be reached");
    const end = vi.fn(async () => {});
    await endSessionSavingFirst({ ...everythingSaved, dirty: true }, () => Promise.reject(failure), end);
    expect(toastError).toHaveBeenCalledWith(failure);
    expect(end).toHaveBeenCalledTimes(1);
  });
});
