import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import fixture from "../api/translators.fixture.json";
import type { DeploymentTranslator } from "../api/types";
import { TranslatorFields } from "../components/TranslatorFields";
import { SAMPLE_RATES, blankTranslatorForm } from "../translators";
import { ORGANISATION_TRANSLATORS_HINT, providedNotice } from "./Translator";

const STORED = fixture.operator_translator as DeploymentTranslator;

describe("the operator's translator page", () => {
  it("says nothing is set, and names the host once one is, and says whose voices it hears", () => {
    expect(providedNotice(null)).toContain("None is set");
    const notice = providedNotice(STORED);
    expect(notice).toContain("operators-translate.example.com");
    expect(notice).toContain("every translated call that reaches it");
  });

  it("says what turning the setting off does, including that an organisation's own is kept", () => {
    expect(ORGANISATION_TRANSLATORS_HINT).toContain("kept but not used");
  });
});

describe("the fields both translator pages share", () => {
  const render = (hasStoredSecret: boolean) =>
    renderToStaticMarkup(
      createElement(TranslatorFields, {
        form: blankTranslatorForm(),
        onChange: () => undefined,
        rates: SAMPLE_RATES,
        hasStoredSecret,
        secretHint: "What it proves itself with.",
      }),
    );

  it("offers exactly the rates it is given, with the default chosen", () => {
    const html = render(false);
    for (const rate of SAMPLE_RATES) expect(html).toContain(`${rate / 1000} kHz`);
    expect(html).toMatch(/<option value="16000" selected/);
  });

  it("says a stored secret is kept when left blank, and cannot be read back", () => {
    expect(render(true)).toContain("Leave blank to keep it");
    expect(render(true)).toContain("Unchanged");
    expect(render(false)).toContain("What it proves itself with.");
    expect(render(false)).not.toContain("Leave blank to keep it");
  });
});
