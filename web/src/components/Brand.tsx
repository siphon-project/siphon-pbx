// The deployment's logo tile and wordmark, wherever the product names itself: a sidebar, a sign-in card,
// a setup page. One component, so a brand set in the console reaches every one of them.

import type { ReactNode } from "react";
import type { StatusBrand } from "../api/types";
import { useBrand, wordmarkParts } from "../brand";
import { Logo } from "./Icon";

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
  const { lead, tail } = wordmarkParts(shown.product_name);
  const content = (
    <>
      <Logo brand={shown} />
      <div className="wordmark">
        {lead}
        <b>{tail}</b>
        {tag !== undefined ? (
          <span className="tag" title={tagTitle}>
            {tag}
          </span>
        ) : null}
      </div>
    </>
  );
  return layout === "sidebar" ? (
    <div className="brand">{content}</div>
  ) : (
    <div className="row" style={{ gap: 11 }}>
      {content}
    </div>
  );
}
