import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import type { DefaultFlowUpdate, OrganisationDefaultFlow } from "../api/types";
import {
  DefaultFlowReport,
  confirmationMessage,
  groupDefaultFlows,
  wouldUpdate,
} from "./DefaultFlowUpdate";

const entry = (name: string, status: OrganisationDefaultFlow["status"], reason: string | null = null) => ({
  organisation: `org-${name}`,
  name,
  flow: status === "no_provenance" ? null : `flow-${name}`,
  status,
  reason,
  published_version: status === "updated" ? 2 : null,
});

const PREVIEW: DefaultFlowUpdate = {
  dry_run: true,
  version: "recording/1",
  organisations: [
    entry("Unchanged Office", "would_update"),
    entry("Edited Office", "edited", "the live version is not the one the default produced"),
    entry("Old Office", "no_provenance", "no provenance was recorded"),
    entry("Current Office", "up_to_date"),
  ],
};

describe("bringing organisations up to the current default flow", () => {
  it("groups the preview as will be updated, edited, no provenance and up to date, in that order", () => {
    expect(groupDefaultFlows(PREVIEW).map((group) => group.title)).toEqual([
      "Will be updated",
      "Edited, not updated",
      "No provenance recorded",
      "Up to date",
    ]);
    expect(wouldUpdate(PREVIEW)).toBe(1);
  });

  it("names every organisation under its group, with the reason it was left alone", () => {
    const html = renderToStaticMarkup(createElement(DefaultFlowReport, { update: PREVIEW }));
    for (const name of ["Unchanged Office", "Edited Office", "Old Office", "Current Office"]) {
      expect(html).toContain(name);
    }
    expect(html).toContain("the live version is not the one the default produced");
    expect(html).toContain("Left exactly as it is");
  });

  it("shows a result with the version each organisation went live on, and no group that is empty", () => {
    const html = renderToStaticMarkup(
      createElement(DefaultFlowReport, {
        update: { dry_run: false, version: "recording/1", organisations: [entry("Unchanged Office", "updated")] },
      }),
    );
    expect(html).toContain("Updated (1)");
    expect(html).toContain("Version 2 is live");
    expect(html).not.toContain("Edited, not updated");
  });

  it("says there is nothing to do when no organisation has a default flow", () => {
    const html = renderToStaticMarkup(
      createElement(DefaultFlowReport, { update: { dry_run: true, version: "plain/1", organisations: [] } }),
    );
    expect(html).toContain("nothing to bring up to date");
  });

  it("asks for confirmation with the count the preview showed, and says edited flows are not touched", () => {
    const one = confirmationMessage(1);
    expect(one).toContain("1 organisation will");
    expect(one).toContain("roll back");
    expect(one).toContain("edited is not touched");
    // The control: more than one is plural, so the count is read from the argument.
    expect(confirmationMessage(3)).toContain("3 organisations will");
  });
});
