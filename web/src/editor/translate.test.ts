// What a Translate block says about itself, on the canvas and in its form. The catalogue entry and the
// ports are held to the Rust model by the shared fixtures; what is here is the browser's part.

import { describe, expect, it } from "vitest";
import { blockInfo, newBlock } from "../flow/catalogue";
import type { Block } from "../flow/model";
import { portLabel, ports } from "../flow/model";
import type { Directory } from "../directory";
import { blockParams, blockTitle } from "./summary";
import { calleeWithKind, sameLanguageProblem, translateLanguageProblem, translateLanguageValue } from "./translateStep";

const directory = {
  loaded: true,
  extensions: [],
  prompts: [],
  mailboxes: [],
  schedules: [],
  toggles: [],
  featureCodes: [],
  queues: [],
  trunks: [],
  numbers: [],
  voiceBots: [],
  announcementEndpoints: [],
  providedVoiceBot: [],
  providedAnnouncementEndpoint: [],
  flows: [],
  transferDestinations: [],
} as unknown as Directory;

const answering: Block = {
  type: "translate",
  caller_language: "en",
  callee_language: { kind: "answering_user", fallback: "nl" },
};
const fixed: Block = { type: "translate", caller_language: "en-GB", callee_language: { kind: "fixed", language: "zh-Hant" } };

describe("a Translate block", () => {
  it("is in the voice AI family with a line icon, and says what it is", () => {
    const info = blockInfo("translate");
    expect(info.family).toBe("voice_ai");
    expect(info.name).toBe("Translate");
    expect(info.icon).toBe("translate");
  });

  it("starts as a valid document, with the callee's language taken from whoever answers", () => {
    const block = newBlock("translate", {});
    expect(block).toEqual({
      type: "translate",
      caller_language: "en",
      callee_language: { kind: "answering_user", fallback: "en" },
    });
  });

  it("has a next port and a failed port, and the failed one is named for what it means", () => {
    expect(ports(answering)).toEqual(["next", "failed"]);
    expect(portLabel(answering, "failed")).toBe("not translated");
    // The control: the transcript's own failed port keeps its own words.
    expect(portLabel({ type: "transcribe", summarise: false }, "failed")).toBe("not transcribed");
  });

  it("says on the canvas who is translated into what, and that the call's audio leaves", () => {
    expect(blockTitle(answering, directory)).toBe("Translate");
    expect(blockParams(answering, directory)).toEqual(["en to whoever answers (nl if unset)", "call audio leaves"]);
    expect(blockParams(fixed, directory)).toEqual(["en-GB to zh-Hant", "call audio leaves"]);
  });
});

describe("the Translate form's language fields", () => {
  it("accepts a tag in any case and stores it normalised", () => {
    expect(translateLanguageProblem("EN-gb")).toBeNull();
    expect(translateLanguageValue("EN-gb")).toBe("en-GB");
    expect(translateLanguageValue("zh-hant")).toBe("zh-Hant");
  });

  it("refuses a blank and a malformed tag, which the spoken-language setting would accept or refuse differently", () => {
    expect(translateLanguageProblem("")).not.toBeNull();
    expect(translateLanguageValue("")).toBeNull();
    for (const bad of ["english", "en_GB", "en-GBR", "e"]) {
      expect(translateLanguageProblem(bad), bad).not.toBeNull();
      expect(translateLanguageValue(bad), bad).toBeNull();
    }
  });

  it("carries a language over when the callee's policy changes, in both directions", () => {
    expect(calleeWithKind({ kind: "answering_user", fallback: "nl" }, "fixed")).toEqual({ kind: "fixed", language: "nl" });
    expect(calleeWithKind({ kind: "fixed", language: "de" }, "answering_user")).toEqual({ kind: "answering_user", fallback: "de" });
    const same = { kind: "fixed", language: "de" } as const;
    expect(calleeWithKind(same, "fixed")).toBe(same);
  });

  it("says when a fixed callee language is the caller's own, and not for the answering user's fallback or a different tag", () => {
    expect(sameLanguageProblem("en", { kind: "fixed", language: "EN" })).not.toBeNull();
    expect(sameLanguageProblem("en", { kind: "fixed", language: "nl" })).toBeNull();
    expect(sameLanguageProblem("en", { kind: "fixed", language: "en-GB" })).toBeNull();
    expect(sameLanguageProblem("en", { kind: "answering_user", fallback: "en" })).toBeNull();
  });
});
