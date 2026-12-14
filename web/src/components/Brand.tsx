// The deployment's logo tile and wordmark, wherever the product names itself: a sidebar, a sign-in card,
// a setup page. One component, so a brand set in the console reaches every one of them.
//
// A brand with a full logo shows that instead of the tile and the wordmark. With a dark one beside it, the
// theme decides which shows: both are in the page and app.css's theme tokens hide one, so it follows the
// reader's choice, their system's, and a preview's own theme alike without the component knowing which.

import type { ReactNode } from "react";
import type { StatusBrand } from "../api/types";
import { appUrl } from "../base";
import { brandAssetUrl, hasAsset, showsKitLockup, useBrand, wordmarkParts } from "../brand";
import { Logo } from "./Icon";

/** The brand's full logo, or `null` when it has none: the light one, and the dark one beside it when set. */
function FullLogo({ brand }: { brand: StatusBrand }) {
  if (!hasAsset(brand, "logo_light")) return null;
  const dark = hasAsset(brand, "logo_dark");
  return (
    <span className={dark ? "logo-full themed" : "logo-full"}>
      <img className="logo-light" src={brandAssetUrl("logo_light", brand.revision)} alt={brand.product_name} />
      {dark ? <img className="logo-dark" src={brandAssetUrl("logo_dark", brand.revision)} alt={brand.product_name} /> : null}
    </span>
  );
}

/** The SIPhon kit's "SIPhon /pbx" lockup, outlined so it needs no font: the ink one, and the reversed one beside it
 *  for the dark theme, the way a deployment's own two logos are shown. */
function KitLockup() {
  return (
    <span className="logo-full themed">
      <img className="logo-light" src={appUrl("/brand/siphon-pbx.svg")} alt="SIPhon /pbx" />
      <img className="logo-dark" src={appUrl("/brand/siphon-pbx-reversed.svg")} alt="SIPhon /pbx" />
    </span>
  );
}

export function Brand({
  layout = "card",
  tag,
  tagTitle,
  brand,
}: {
  /** A sidebar's header, or a row at the top of a card. */
  layout?: "sidebar" | "card";
  /** A line under the wordmark: the organisation's name, or "operator". */
  tag?: ReactNode;
  tagTitle?: string;
  /** Values to show instead of the deployment's, for a preview. */
  brand?: StatusBrand;
}) {
  const deployment = useBrand();
  const shown = brand ?? deployment;
  const full = FullLogo({ brand: shown }) ?? (showsKitLockup(shown) ? KitLockup() : null);
  const tagLine =
    tag !== undefined ? (
      <span className="tag" title={tagTitle}>
        {tag}
      </span>
    ) : null;
  let content: ReactNode;
  if (full) {
    // The logo carries the name, so the tag is all that is left of the wordmark.
    content = (
      <div className="brand-full">
        {full}
        {tagLine ? <div className="wordmark">{tagLine}</div> : null}
      </div>
    );
  } else {
    const { lead, tail } = wordmarkParts(shown.product_name);
    content = (
      <>
        <Logo brand={shown} />
        <div className="wordmark">
          {lead}
          <b>{tail}</b>
          {tagLine}
        </div>
      </>
    );
  }
  return layout === "sidebar" ? (
    <div className="brand">{content}</div>
  ) : (
    <div className="row" style={{ gap: 11 }}>
      {content}
    </div>
  );
}
