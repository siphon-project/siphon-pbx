import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import served from "../api/deployment-announcement-endpoint.fixture.json";
import type {
  DeploymentAnnouncementEndpoint,
  DeploymentAnnouncementEndpointWritten,
  ProvidedAnnouncementEndpoint,
} from "../api/types";
import {
  MIN_SIGNING_SECRET,
  deploymentEndpointProblem,
  endpointNotice,
  removeBlockedReason,
} from "../deploymentAnnouncementEndpoint";
import { AnnouncementEndpointBody } from "./AnnouncementEndpoint";

// The JSON the server serialisers wrote, pinned by the Rust test that writes this file.
const view = served.view as DeploymentAnnouncementEndpoint;
const locked = served.locked as DeploymentAnnouncementEndpoint;
const made = served.made as DeploymentAnnouncementEndpointWritten;
const kept = served.kept as DeploymentAnnouncementEndpointWritten;
const provided = served.provided as ProvidedAnnouncementEndpoint;

const noop = () => {};
function body(stored: DeploymentAnnouncementEndpoint | null, secret: string | null, removeRefusal: string | null = null) {
  return renderToStaticMarkup(
    createElement(AnnouncementEndpointBody, {
      stored,
      secret,
      removeRefusal,
      onDismissSecret: noop,
      onSaved: noop,
      onRotate: noop,
      onRemove: noop,
    }),
  );
}

describe("what the server wrote", () => {
  it("carries the secret once on a write that made it, and null on one that kept it", () => {
    expect(made.signing_secret).toMatch(/^[0-9a-f]{64}$/);
    expect(kept.signing_secret).toBeNull();
    // A read never carries it, and an organisation sees only an id, a name and the switch.
    expect(JSON.stringify(view)).not.toContain('"signing_secret"');
    expect(Object.keys(provided).sort()).toEqual(["id", "name", "organisations_may_add_endpoints"]);
  });
});

describe("the operator's announcement endpoint page", () => {
  it("says what the endpoint is for before one is set, and where calls go once it is", () => {
    expect(endpointNotice(null)).toContain("None is set");
    const notice = endpointNotice(view);
    expect(notice).toContain(view.host);
    expect(notice).toContain("sees its name and nothing else");
    expect(notice).not.toContain("None is set");
  });

  it("shows the stored endpoint, the server's sentence for its context and the switch state", () => {
    const shown = body(view, null);
    expect(shown).toContain('value="Announcements"');
    expect(shown).toContain(`value="${view.url}"`);
    expect(shown).toContain(view.host);
    expect(shown).toContain("Organisations may add announcement endpoints of their own");
    expect(shown).toContain('aria-checked="true"');
    expect(shown).toContain("New secret");
    expect(shown).toContain("Remove");
    // The control: the same page with the switch off shows it off.
    expect(body(locked, null)).toContain('aria-checked="false"');
  });

  it("offers no New secret or Remove before one is set, and treats the signing secret as optional", () => {
    const empty = body(null, null);
    expect(empty).not.toContain("New secret");
    expect(empty).not.toContain(">Remove<");
    expect(empty).toContain("Optional. Leave empty and one is made and shown once");
  });

  it("shows the secret once while it is held, and never otherwise", () => {
    const secret = made.signing_secret ?? "";
    const shown = body(made, secret);
    expect(shown).toContain("shown once");
    expect(shown).toContain(secret);
    expect(shown).toContain("I have copied it");
    // The control: with none held the page carries nothing of it.
    const hidden = body(kept, null);
    expect(hidden).not.toContain(secret);
    expect(hidden).not.toContain("I have copied it");
  });

  it("disables Remove with the reason while organisations may not add endpoints, and not otherwise", () => {
    expect(removeBlockedReason(locked)).toContain("Not while organisations may not add endpoints");
    expect(removeBlockedReason(view)).toBeNull();
    const off = body(locked, null);
    expect(off).toContain("Not while organisations may not add endpoints");
    expect(off).toMatch(/<button[^>]*class="btn danger"[^>]*disabled=""/);
    expect(body(view, null)).not.toMatch(/class="btn danger"[^>]*disabled/);
  });

  it("prints the server's refusal of a removal as it said it", () => {
    const message = "the announcement endpoint is named by a flow in an organisation, so it cannot be removed";
    expect(body(view, null, message)).toContain(message);
    expect(body(view, null)).not.toContain(message);
  });
});

describe("what the form may send", () => {
  const form = { name: "Announcements", url: "https://announcements.example.com/audio", signingSecret: "" };

  it("accepts a blank secret, which keeps or makes one, beside a secret of the minimum length", () => {
    expect(deploymentEndpointProblem(form)).toBeNull();
    expect(deploymentEndpointProblem({ ...form, signingSecret: "a".repeat(MIN_SIGNING_SECRET) })).toBeNull();
    expect(deploymentEndpointProblem({ ...form, signingSecret: "a".repeat(MIN_SIGNING_SECRET - 1) })).toContain(
      "at least 32",
    );
  });

  it("refuses an empty name and an address that is not https", () => {
    expect(deploymentEndpointProblem({ ...form, name: " " })).toContain("name");
    expect(deploymentEndpointProblem({ ...form, url: "http://announcements.example.com/audio" })).toContain("https");
  });
});
