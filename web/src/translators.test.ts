import { describe, expect, it } from "vitest";
import fixture from "./api/translators.fixture.json";
import type {
  DeploymentTranslator,
  OrganisationUser,
  TranslatorSettingsRead,
} from "./api/types";
import {
  DEFAULT_SAMPLE_RATE,
  PROVIDED_BY_DEPLOYMENT,
  SAMPLE_RATES,
  blankDeploymentTranslatorForm,
  blankTranslatorForm,
  deploymentTranslatorFormFor,
  deploymentTranslatorProblem,
  deploymentTranslatorSettings,
  mayAddTranslator,
  translatorFormFor,
  translatorProblem,
  translatorSettings,
  whoseTranslator,
} from "./translators";

// What the server actually emitted (`web/src/api/translators.fixture.json`, written by a Rust test), read
// into the types the console is written against.
const none = fixture.organisation_with_none as TranslatorSettingsRead;
const limited = fixture.organisation_limited_to_the_operators as TranslatorSettingsRead;
const own = fixture.organisation_translator as TranslatorSettingsRead;
const operators = fixture.operator_translator as DeploymentTranslator;
const user = fixture.user_with_a_spoken_language as OrganisationUser;

const at = (endpoint: string, secret = "") => ({ ...blankTranslatorForm(), endpoint, secret });

describe("what the server emits for translators", () => {
  it("serves the same sample rates the form starts from, and the default is one of them", () => {
    expect(none.sample_rates).toEqual([...SAMPLE_RATES]);
    expect(SAMPLE_RATES).toContain(DEFAULT_SAMPLE_RATE);
    expect(none.translator ?? null).toBeNull();
    expect(none.provided ?? null).toBeNull();
  });

  it("never carries a secret, only whether one is stored", () => {
    expect(JSON.stringify(fixture)).not.toContain("translator-secret");
    expect(own.translator?.has_secret).toBe(true);
    expect(operators.has_secret).toBe(true);
    expect(Object.keys(own.translator ?? {})).not.toContain("secret");
  });

  it("shows an organisation only whether it may add its own, never where the operator's is", () => {
    expect(limited.provided).toEqual({ organisations_may_add_translators: false });
    expect(JSON.stringify(limited)).not.toContain("operators-translate");
  });

  it("refuses an organisation's save with the code the console branches on", () => {
    expect(fixture.organisation_refused.error.code).toBe(PROVIDED_BY_DEPLOYMENT);
  });

  it("carries the language a person speaks beside, not instead of, the console's", () => {
    expect(user.spoken_language).toBe("nl-NL");
    expect(fixture.member_session_spoken_language).toBe("nl-NL");
  });
});

describe("an organisation's translator form", () => {
  it("reads a stored translator back without its secret", () => {
    const form = translatorFormFor(own.translator!);
    expect(form).toEqual({ endpoint: "wss://own.example.com/calls", secret: "", sampleRate: 48000 });
  });

  it("sends an empty secret as null, which keeps the stored one", () => {
    expect(translatorSettings(at("  wss://translate.example.com/calls  "))).toEqual({
      endpoint: "wss://translate.example.com/calls",
      secret: null,
      sample_rate: DEFAULT_SAMPLE_RATE,
    });
    expect(translatorSettings(at("wss://translate.example.com/calls", " a-secret-long-enough "))).toMatchObject({
      secret: "a-secret-long-enough",
    });
  });

  it("accepts wss anywhere and ws only to a loopback address written out, each beside the refusal", () => {
    for (const accepted of [
      "wss://translate.example.com/calls",
      "ws://127.0.0.1:9100/calls",
      "ws://[::1]:9100/calls",
    ]) {
      expect(translatorProblem(at(accepted), SAMPLE_RATES), accepted).toBeNull();
    }
    for (const refused of [
      "ws://translate.example.com/calls",
      "ws://localhost:9100/calls",
      "https://translate.example.com/calls",
      "translate.example.com",
      "",
    ]) {
      expect(translatorProblem(at(refused), SAMPLE_RATES), refused).not.toBeNull();
    }
    expect(translatorProblem(at("ws://translate.example.com/calls"))).toContain("clear text");
  });

  it("takes only the sample rates the server serves, and says which", () => {
    for (const rate of SAMPLE_RATES) {
      expect(translatorProblem({ ...at("wss://t.example.com"), sampleRate: rate }, SAMPLE_RATES)).toBeNull();
    }
    const refused = translatorProblem({ ...at("wss://t.example.com"), sampleRate: 44100 }, SAMPLE_RATES);
    expect(refused).toContain("8000, 16000, 24000, 48000");
  });

  it("asks for no secret, since a translator on loopback being set up has none yet", () => {
    expect(translatorProblem(at("ws://127.0.0.1:9100/calls"), SAMPLE_RATES)).toBeNull();
    expect(translatorProblem(at("wss://t.example.com", "short"), SAMPLE_RATES)).toContain("at least 16");
    expect(translatorProblem(at("wss://t.example.com", "a-secret-long-enough"), SAMPLE_RATES)).toBeNull();
  });
});

describe("the operator's translator form", () => {
  it("needs a secret the first time and not once one is stored", () => {
    const form = { ...blankTranslatorForm(), endpoint: "wss://translate.example.com/calls" };
    expect(deploymentTranslatorProblem(form, false)).toBe("Give it a secret.");
    expect(deploymentTranslatorProblem(form, true)).toBeNull();
    expect(deploymentTranslatorProblem({ ...form, secret: "a-secret-long-enough" }, false)).toBeNull();
  });

  it("starts with organisations allowed their own, as every deployment had it", () => {
    expect(blankDeploymentTranslatorForm().organisationsMayAdd).toBe(true);
  });

  it("reads the stored one back with its setting, and sends the setting with it", () => {
    const form = deploymentTranslatorFormFor(operators);
    expect(form.organisationsMayAdd).toBe(false);
    expect(form.sampleRate).toBe(24000);
    expect(deploymentTranslatorSettings(form)).toEqual({
      endpoint: "wss://operators-translate.example.com/calls",
      secret: null,
      sample_rate: 24000,
      organisations_may_add_translators: false,
    });
  });
});

describe("whose translator is used", () => {
  it("says so for each of the four combinations", () => {
    expect(whoseTranslator(null, null)).toBe("No translator is set up.");
    expect(whoseTranslator(own.translator!, null)).toContain("own translator is used");
    const allowed = { organisations_may_add_translators: true };
    const locked = { organisations_may_add_translators: false };
    expect(whoseTranslator(null, allowed)).toContain("because this organisation has none");
    expect(whoseTranslator(own.translator!, allowed)).toContain("ahead of the one the operator provides");
    expect(whoseTranslator(null, locked)).toContain("only that one");
    expect(whoseTranslator(own.translator!, locked)).toContain("kept but not used");
  });

  it("lets an organisation add its own unless the operator limits it", () => {
    expect(mayAddTranslator(null)).toBe(true);
    expect(mayAddTranslator(undefined)).toBe(true);
    expect(mayAddTranslator({ organisations_may_add_translators: true })).toBe(true);
    expect(mayAddTranslator(limited.provided)).toBe(false);
  });
});
