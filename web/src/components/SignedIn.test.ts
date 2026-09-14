import { beforeEach, describe, expect, it, vi } from "vitest";
import { endSession } from "./SignedIn";
import { toastError } from "./Toasts";

vi.mock("./Toasts", () => ({ toastError: vi.fn() }));

describe("signing out", () => {
  beforeEach(() => {
    vi.mocked(toastError).mockClear();
  });

  it("signs the browser out once the server has ended the session", async () => {
    const steps: string[] = [];
    await endSession(
      async () => {
        steps.push("ended");
      },
      () => steps.push("signed out"),
    );
    expect(steps).toEqual(["ended", "signed out"]);
    expect(toastError).not.toHaveBeenCalled();
  });

  it("reports a session the server could not end and still signs the browser out", async () => {
    const failure = new Error("siphon-pbx cannot be reached");
    const onSignedOut = vi.fn();
    await endSession(() => Promise.reject(failure), onSignedOut);
    expect(toastError).toHaveBeenCalledWith(failure);
    expect(onSignedOut).toHaveBeenCalledTimes(1);
  });
});
