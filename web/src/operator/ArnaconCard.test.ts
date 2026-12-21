// The operator's Arnacon card: whether the deployment is an app endpoint, and what it does with calls.

import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import fixture from "../api/arnacon.fixture.json";
import type { ArnaconDeployment } from "../api/types";
import { ArnaconDeploymentCard } from "./ArnaconCard";

const deployment = fixture.operator as ArnaconDeployment;

function card(shown: ArnaconDeployment): string {
  return renderToStaticMarkup(createElement(ArnaconDeploymentCard, { deployment: shown }));
}

describe("the operator's Arnacon card", () => {
  it("shows the app domain an identity is reached under, its DNS record, and what calls reach the app", () => {
    const html = card(deployment);
    expect(html).toContain("apps.example.com");
    expect(html).toContain("sip:&lt;identity&gt;@apps.example.com");
    expect(html).toContain("A or AAAA record");
    expect(html).toContain("rings its app beside its phones");
    expect(html).toContain("Calls from the app are not routed yet");
    // Signing in and waking an app work since the signature check and the push landed.
    expect(html).not.toContain("refused for now");
    expect(html).not.toContain("not an Arnacon app endpoint");
  });

  it("says how to make a deployment without a domain an endpoint, and shows no domain", () => {
    const html = card({ enabled: false, domain: null });
    expect(html).toContain("not an Arnacon app endpoint");
    expect(html).toContain("SIPHON_PBX_ARNACON_DOMAIN");
    expect(html).not.toContain("apps.example.com");
    expect(html).not.toContain("rings its app beside its phones");
  });
});
