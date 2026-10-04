import { describe, expect, it } from "vitest";

import {
  MIN_SECRET_LENGTH,
  blankTranscriberForm,
  formFor,
  parseEndpoint,
  transcriberProblem,
  transcriberSettings,
  transcriberWarning,
} from "./transcription";

const at = (endpoint: string, secret = ""): { endpoint: string; secret: string } => ({
  endpoint,
  secret,
});

describe("a transcriber's address", () => {
  it("accepts wss anywhere and plain ws only to a loopback address written out", () => {
    for (const accepted of [
      "wss://transcribe.example.com/calls",
      "wss://transcribe.example.com",
      "ws://127.0.0.1:9100/calls",
      "ws://127.0.0.1",
      "ws://[::1]:9100/calls",
    ]) {
      expect(transcriberProblem(at(accepted), false), accepted).toBeNull();
    }
  });

  it("refuses plain ws to anything else, and says what to do instead", () => {
    // `localhost` is the one worth a case of its own: it reads as loopback and is a name, so it can be
    // made to resolve anywhere. The server refuses it for that reason and so does this.
    for (const refused of ["ws://transcribe.example.com/calls", "ws://localhost:9100/calls"]) {
      const problem = transcriberProblem(at(refused), false);
      expect(problem, refused).toContain("clear text");
      expect(problem, refused).toContain("wss://");
    }
  });

  it("refuses anything that is not a WebSocket address at all", () => {
    for (const refused of [
      "https://transcribe.example.com/calls",
      "transcribe.example.com",
      "wss://",
      "wss://user:pass@transcribe.example.com/calls",
      "wss://transcribe.example.com/calls/",
      "wss://transcribe.example.com/calls?call=1",
      "",
      "   ",
    ]) {
      expect(transcriberProblem(at(refused), false), refused).not.toBeNull();
    }
  });

  it("reads the host out of the authority, which is what the page shows as where a voice goes", () => {
    expect(parseEndpoint("wss://transcribe.example.com:443/calls")).toEqual({
      secure: true,
      host: "transcribe.example.com",
    });
    expect(parseEndpoint("ws://[::1]:9100/calls")).toEqual({ secure: false, host: "[::1]" });
    expect(parseEndpoint("not an address")).toBeNull();
  });
});

describe("a transcriber's secret", () => {
  it("is refused when it is too short to tell a stranger apart", () => {
    const problem = transcriberProblem(at("wss://transcribe.example.com/calls", "short"), false);
    expect(problem).toContain(String(MIN_SECRET_LENGTH));
    // And the control: one long enough is accepted on the same address.
    expect(
      transcriberProblem(at("wss://transcribe.example.com/calls", "s".repeat(MIN_SECRET_LENGTH)), false),
    ).toBeNull();
  });

  it("is not required to save, but not having one is warned about", () => {
    const form = at("wss://transcribe.example.com/calls");
    // Saveable: a transcriber still being set up legitimately has none yet.
    expect(transcriberProblem(form, false)).toBeNull();
    // And warned about, because the consequence is that nothing is transcribed at all rather than that
    // something is less safe. That distinction is the whole reason this is a warning and not a refusal.
    const warning = transcriberWarning(form, false);
    expect(warning).toContain("refuse every transcript");
    expect(warning).toContain("will not be transcribed");
  });

  it("is not warned about once one is stored, or once one is typed", () => {
    const form = at("wss://transcribe.example.com/calls");
    expect(transcriberWarning(form, true)).toBeNull();
    expect(transcriberWarning(at(form.endpoint, "a-long-enough-secret"), false)).toBeNull();
  });

  it("is sent as null when blank, so a save that changes the address keeps the credential", () => {
    // The field cannot be prefilled — there is no way to read a secret back — so a blank one has to mean
    // "leave it alone". Sending "" would clear the credential of anybody correcting a typo in the host.
    expect(transcriberSettings(at("wss://transcribe.example.com/v2/calls"))).toEqual({
      endpoint: "wss://transcribe.example.com/v2/calls",
      secret: null,
    });
    expect(transcriberSettings(at("wss://transcribe.example.com/v2/calls", "  a-new-secret-value  "))).toEqual(
      { endpoint: "wss://transcribe.example.com/v2/calls", secret: "a-new-secret-value" },
    );
  });

  it("is never prefilled from what is stored", () => {
    expect(formFor("wss://transcribe.example.com/calls")).toEqual({
      endpoint: "wss://transcribe.example.com/calls",
      secret: "",
    });
    expect(blankTranscriberForm()).toEqual({ endpoint: "", secret: "" });
  });
});
