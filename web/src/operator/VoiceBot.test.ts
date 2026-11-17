import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import type { DeploymentVoiceBot } from "../api/types";
import { ProvidedBot, onlyTheOperatorsBot } from "../pages/VoiceBots";
import {
  NewOrganisationsSetting,
  OrganisationBotsSetting,
  deploymentVoiceBotProblem,
  providedNotice,
} from "./VoiceBot";

const STORED: DeploymentVoiceBot = {
  id: "0b6c3f5e-2a4d-4e0f-9a4b-1c2d3e4f5a6b",
  name: "Receptionist",
  endpoint: "wss://bot.example.com/stream",
  endpoint_host: "bot.example.com",
  has_secret: true,
  default_flow_for_new_organisations: false,
  organisations_may_add_bots: true,
  context: "none",
  context_sends: "what the server says it sends",
  media: "engine_turns",
  media_describes: "what the server says it does",
  audio: {},
  created_at: "2026-10-18T00:00:00Z",
  updated_at: "2026-10-18T00:00:00Z",
};

describe("the operator's voice bot page", () => {
  /** The rule the server applies, said where the operator sets it: an organisation's own bots come first. */
  it("says when a voice block reaches the bot, and that an organisation's own bots come first", () => {
    for (const stored of [null, STORED]) {
      const notice = providedNotice(stored);
      expect(notice).toContain("names no bot");
      expect(notice).toContain("own bots always come first");
    }
    expect(providedNotice(null)).toContain("takes its unavailable output");
    // Where every organisation's callers go is said as a fact once it is set.
    expect(providedNotice(STORED)).toContain("bot.example.com");
    expect(providedNotice(STORED)).toContain("sees its name and nothing else");
  });

  it("asks for a secret the first time and not once one is stored", () => {
    const form = { name: "Receptionist", endpoint: "wss://bot.example.com/stream", secret: "" };
    expect(deploymentVoiceBotProblem(form, false)).toBe("Give it a secret.");
    // The control: the same form against a stored secret can be sent, since an empty one keeps it.
    expect(deploymentVoiceBotProblem(form, true)).toBeNull();
    expect(deploymentVoiceBotProblem({ ...form, name: " " }, true)).toBe("Give it a name.");
    expect(deploymentVoiceBotProblem({ ...form, endpoint: "bot.example.com" }, true)).toBe(
      "Give the address it is reached at.",
    );
  });

  /** The setting says that only organisations created from now on are affected, and what the flow takes. */
  it("offers the new-organisation flow as a switch that shows its state and says existing ones are untouched", () => {
    const off = renderToStaticMarkup(createElement(NewOrganisationsSetting, { checked: false, onChange: () => {} }));
    expect(off).toContain('aria-checked="false"');
    expect(off).toContain("created from now on");
    expect(off).toContain("already exist are not touched");
    expect(off).toContain("no other flow claims");
    // The control: the same switch on says so, so the state above is read from the prop.
    const on = renderToStaticMarkup(createElement(NewOrganisationsSetting, { checked: true, onChange: () => {} }));
    expect(on).toContain('aria-checked="true"');
  });

  it("offers whether organisations may add their own bot as a switch saying what off means", () => {
    const off = renderToStaticMarkup(createElement(OrganisationBotsSetting, { checked: false, onChange: () => {} }));
    expect(off).toContain("Organisations may add their own voice bot");
    expect(off).toContain('aria-checked="false"');
    expect(off).toContain("the only one any organisation uses");
    const on = renderToStaticMarkup(createElement(OrganisationBotsSetting, { checked: true, onChange: () => {} }));
    expect(on).toContain('aria-checked="true"');
  });
});

describe("the operator's bot on an organisation's voice bots page", () => {
  /** Read only, marked as the operator's, and by name alone: where it is is not the organisation's to see. */
  it("shows its name, marked as provided by the operator and read only, and nothing else about it", () => {
    const shown = renderToStaticMarkup(createElement(ProvidedBot, { provided: { name: "Receptionist", organisations_may_add_bots: true }, ownBots: 0 }));
    expect(shown).toContain("Receptionist");
    expect(shown).toContain("Provided by the operator");
    expect(shown).toContain("read only");
    expect(shown).toContain("while this organisation has no bot of its own");
    expect(shown).not.toContain("Remove");
    expect(shown).not.toContain("Change");
    // With a bot of its own the organisation is told the operator's is not reached, which is the control.
    const behind = renderToStaticMarkup(createElement(ProvidedBot, { provided: { name: "Receptionist", organisations_may_add_bots: true }, ownBots: 1 }));
    expect(behind).toContain("goes to this organisation&#x27;s own bots first");
  });

  it("says the provider chose it as the only bot, and the page offers no way to add one, when organisations may not", () => {
    const locked = { name: "Receptionist", organisations_may_add_bots: false };
    const shown = renderToStaticMarkup(createElement(ProvidedBot, { provided: locked, ownBots: 1 }));
    expect(shown).toContain("the provider chose it as the only bot");
    expect(shown).not.toContain("own bots first");
    expect(onlyTheOperatorsBot(locked)).toBe(true);
    // The controls: allowed, or no bot provided at all, and the page offers adding one as it always did.
    expect(onlyTheOperatorsBot({ ...locked, organisations_may_add_bots: true })).toBe(false);
    expect(onlyTheOperatorsBot(null)).toBe(false);
  });
});

describe("the operator's prepare settings", () => {
  const form = { name: "Receptionist", endpoint: "wss://bot.example.com/stream", secret: "" };

  it("are checked beside the rest of the form, with the same form passing when they are good", () => {
    expect(deploymentVoiceBotProblem(form, true)).toBeNull();
    expect(
      deploymentVoiceBotProblem(
        { ...form, prepareUrl: "https://bot.example.com/prepare", instanceDomain: "bots.example.com" },
        true,
      ),
    ).toBeNull();
    expect(deploymentVoiceBotProblem({ ...form, prepareUrl: "http://bot.example.com/prepare" }, true)).toContain(
      "https://",
    );
    expect(deploymentVoiceBotProblem({ ...form, instanceDomain: "*.example.com" }, true)).toContain("wildcard");
  });
});
