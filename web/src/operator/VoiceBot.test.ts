import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import type { DeploymentVoiceBot } from "../api/types";
import { ProvidedBot, onlyTheOperatorsBot } from "../pages/VoiceBots";
import {
  NewOrganisationsSetting,
  OrganisationBotsSetting,
  RecordingSetting,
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
  record_new_organisations: false,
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
    expect(deploymentVoiceBotProblem({ ...form, instanceNetwork: "10.0.0.0/24, fd00::/8" }, true)).toBeNull();
    expect(deploymentVoiceBotProblem({ ...form, instanceNetwork: "bots.example.com" }, true)).toContain(
      "is not a network",
    );
  });
});

describe("the recording of new organisations' calls", () => {
  const NOTICE = {
    duration_ms: 2500,
    sample_rate: 8000,
    channels: 1,
    size_bytes: 40_044,
    updated_at: "2026-11-24T00:00:00Z",
  };
  const shown = (props: Partial<Parameters<typeof RecordingSetting>[0]>) =>
    renderToStaticMarkup(
      createElement(RecordingSetting, {
        stored: STORED,
        record: false,
        flowOn: true,
        busy: false,
        onRecord: () => {},
        onUpload: () => {},
        onRemove: () => {},
        ...props,
      }),
    );

  it("asks for the voice bot to be saved first, with nothing to upload to and the switch unavailable", () => {
    const html = shown({ stored: null });
    expect(html).toContain("Save the voice bot first");
    expect(html).toContain("disabled");
    expect(html).not.toContain("Upload notice");
  });

  it("offers the upload and keeps the switch off and unavailable while no notice is uploaded", () => {
    const html = shown({});
    expect(html).toContain("No notice is uploaded");
    expect(html).toContain("Upload notice");
    expect(html).toMatch(/role="switch"[^>]*disabled/);
    expect(html).toContain('aria-checked="false"');
    expect(html).not.toContain("<audio");
  });

  it("plays the uploaded notice and offers to replace or remove it, with the switch available", () => {
    const html = shown({ stored: { ...STORED, recording_notice: NOTICE } });
    expect(html).toContain("<audio");
    expect(html).toContain("/api/v1/operator/voice-bot/notice");
    expect(html).toContain("Replace");
    expect(html).toContain("Remove");
    expect(html).not.toMatch(/role="switch"[^>]*disabled/);
    expect(html).not.toContain("No notice is uploaded");
  });

  it("will not remove the notice while the setting is on and says why, and shows the state of the switch", () => {
    const stored = { ...STORED, record_new_organisations: true, recording_notice: NOTICE };
    const on = shown({ stored, record: true });
    expect(on).toContain('aria-checked="true"');
    expect(on).toContain("Turn recording off before removing");
    expect(on).toMatch(/<button[^>]*disabled[^>]*>Remove<\/button>/);
    // The control: with the switch off the same notice can be removed.
    const off = shown({ stored: { ...STORED, recording_notice: NOTICE }, record: false });
    expect(off).not.toMatch(/<button[^>]*disabled[^>]*>Remove<\/button>/);
  });

  it("says it only has an effect while new organisations start with the flow", () => {
    const stored = { ...STORED, recording_notice: NOTICE };
    expect(shown({ stored, flowOn: false })).toContain("no effect while");
    expect(shown({ stored, flowOn: true })).not.toContain("no effect while");
  });

  it("holds the form back from turning recording on with no notice uploaded, and lets it through with one", () => {
    const form = { name: "Receptionist", endpoint: "wss://bot.example.com/stream", secret: "" };
    expect(deploymentVoiceBotProblem({ ...form, record: true }, true, false)).toBe(
      "Upload the recording notice first.",
    );
    expect(deploymentVoiceBotProblem({ ...form, record: true }, true, true)).toBeNull();
    expect(deploymentVoiceBotProblem({ ...form, record: false }, true, false)).toBeNull();
  });
});
