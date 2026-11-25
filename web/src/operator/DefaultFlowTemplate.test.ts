import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import fixture from "../api/default-flow-template.fixture.json";
import { ApiError } from "../api/client";
import type { DefaultFlowTemplate, ReplacedDefaultFlow } from "../api/types";
import {
  CLEAR_MESSAGE,
  NO_BOT_HINT,
  RefusalList,
  ReplaceControl,
  TemplateSummary,
  lacksVoiceBot,
  replaceMessage,
  replacedSentence,
  shortDigest,
  templateRefusals,
  whyCannotReplace,
} from "./DefaultFlowTemplate";

const TEMPLATE = fixture.template as unknown as DefaultFlowTemplate;

const refused = () =>
  new ApiError(422, "template_refused", fixture.refused.error.message, fixture.refused);

describe("the default-flow template", () => {
  it("shows where the template came from, its short digest and who set it", () => {
    const html = renderToStaticMarkup(
      createElement(TemplateSummary, { template: TEMPLATE, organisationName: "Source Office" }),
    );
    expect(html).toContain("Source Office");
    expect(html).toContain(TEMPLATE.source_flow_id);
    expect(html).toContain("version 3");
    expect(html).toContain(shortDigest(TEMPLATE.sha256));
    // Only the short form is shown on screen; the full digest sits in the tooltip.
    expect(html).not.toContain(`>${TEMPLATE.sha256}<`);
    expect(html).toContain("Example Operator");
    // Without the name the organisation is still identified, by its id.
    expect(renderToStaticMarkup(createElement(TemplateSummary, { template: TEMPLATE, organisationName: null }))).toContain(
      TEMPLATE.source_organisation_id,
    );
  });

  it("says nothing is set, and that new organisations get the built-in flow", () => {
    const html = renderToStaticMarkup(createElement(TemplateSummary, { template: null, organisationName: null }));
    expect(html).toContain("No template is set");
    expect(html).toContain("built-in default flow");
    expect(html).not.toContain("Digest");
  });

  it("shortens a digest to eight characters", () => {
    expect(shortDigest(TEMPLATE.sha256)).toHaveLength(8);
    expect(TEMPLATE.sha256.startsWith(shortDigest(TEMPLATE.sha256))).toBe(true);
  });

  it("reads every reason out of the 422 the server sent, and none out of another error", () => {
    const reasons = templateRefusals(refused());
    expect(reasons.map((reason) => reason.code)).toEqual(["bot_named", "names_organisation", "several_entries"]);
    expect(reasons[0]?.node).toBe("bot");
    expect(reasons[2]?.node).toBeUndefined();
    // Controls: another 422, a 409 and a plain error carry no reasons.
    expect(templateRefusals(new ApiError(422, "invalid", "no", { error: { code: "invalid" } }))).toEqual([]);
    expect(templateRefusals(new ApiError(409, "no_deployment_voice_bot", "x", fixture.no_bot))).toEqual([]);
    expect(templateRefusals(new Error("x"))).toEqual([]);
  });

  it("lists each refusal with its title, block and reason, and the placeholder hint when the name is held", () => {
    const html = renderToStaticMarkup(createElement(RefusalList, { refusals: templateRefusals(refused()) }));
    expect(html).toContain("3 reasons");
    expect(html).toContain("Voice block names a bot");
    expect(html).toContain("Holds the organisation&#x27;s name");
    expect(html).toContain("More than one entry block");
    expect(html).toContain("at block");
    expect(html).toContain("write {organisation} instead");
    expect(html).toContain("Write {organisation} where");
    // Control: a refusal that does not hold the name carries no placeholder hint.
    const without = renderToStaticMarkup(
      createElement(RefusalList, { refusals: templateRefusals(refused()).filter((r) => r.code === "bot_named") }),
    );
    expect(without).toContain("1 reason)");
    expect(without).not.toContain("Write {organisation} where");
  });

  it("recognises the missing deployment bot by its code and says how to fix it", () => {
    expect(lacksVoiceBot(new ApiError(409, "no_deployment_voice_bot", "x", fixture.no_bot))).toBe(true);
    // Control: another 409 is not that.
    expect(lacksVoiceBot(new ApiError(409, "conflict", "x", fixture.no_template))).toBe(false);
    expect(NO_BOT_HINT).toContain("voice bot");
  });

  it("asks before clearing, saying default flows already made are left alone", () => {
    expect(CLEAR_MESSAGE).toContain("built-in default flow");
    expect(CLEAR_MESSAGE).toContain("left as they are");
  });
});

describe("replacing an organisation's default flow with the template", () => {
  it("explains what the replace does before it is confirmed", () => {
    const message = replaceMessage("Example Office");
    expect(message).toContain("Example Office");
    expect(message).toContain("new published version");
    expect(message).toContain("keeps its name and the numbers");
    expect(message).toContain("previous version is kept");
    expect(message).toContain("draft are discarded");
  });

  it("offers the button while a template is set", () => {
    const html = renderToStaticMarkup(createElement(ReplaceControl, { template: TEMPLATE, busy: false, onAsk: () => {} }));
    expect(html).toContain("Replace default flow with template");
    expect(html).not.toMatch(/<button[^>]*disabled/);
  });

  it("disables the button and says why when no template is set, or while it is being read, or a request runs", () => {
    const none = renderToStaticMarkup(createElement(ReplaceControl, { template: null, busy: false, onAsk: () => {} }));
    expect(none).toMatch(/<button[^>]*disabled/);
    expect(none).toContain("No default-flow template is set");
    const reading = renderToStaticMarkup(createElement(ReplaceControl, { template: undefined, busy: false, onAsk: () => {} }));
    expect(reading).toMatch(/<button[^>]*disabled/);
    const busy = renderToStaticMarkup(createElement(ReplaceControl, { template: TEMPLATE, busy: true, onAsk: () => {} }));
    expect(busy).toMatch(/<button[^>]*disabled/);
    expect(whyCannotReplace(TEMPLATE)).toBeNull();
  });

  it("reports a new version, and an organisation that had no default flow", () => {
    const replaced = fixture.replaced as ReplacedDefaultFlow;
    expect(replacedSentence(replaced)).toBe("Default flow replaced: version 3 is live, version 2 is kept");
    const created = replacedSentence(fixture.replaced_created as ReplacedDefaultFlow);
    expect(created).toContain("had no default flow");
    expect(created).toContain("version 1");
  });
});
