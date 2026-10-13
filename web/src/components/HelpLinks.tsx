// Where an organisation's people find help and the product's documentation: the two links a deployment's
// brand may give. Neither shows while it is not set, and both open away from the app, so a reader keeps the
// page they were on. The server took each only as `https:` (or `mailto:` for support), so it is a link that
// neither runs anything nor travels in the clear.

import type { StatusBrand } from "../api/types";
import { useBrand } from "../brand";
import { Icon, type IconName } from "./Icon";

interface HelpLink {
  label: string;
  icon: IconName;
  href: string;
}

/** The brand's help links, support first, leaving out what it does not give. */
export function helpLinks(brand: Pick<StatusBrand, "support_url" | "docs_url">): HelpLink[] {
  const links: HelpLink[] = [];
  if (brand.support_url) links.push({ label: "Support", icon: "help", href: brand.support_url });
  if (brand.docs_url) links.push({ label: "Documentation", icon: "book", href: brand.docs_url });
  return links;
}

/** The links as a sidebar's foot shows them, a row of small links; nothing while the brand gives none. */
export function HelpLinks({ variant = "sidebar", brand }: { variant?: "sidebar" | "menu"; brand?: StatusBrand }) {
  const deployment = useBrand();
  const links = helpLinks(brand ?? deployment);
  if (links.length === 0) return null;
  if (variant === "menu") {
    return (
      <>
        {links.map((link) => (
          <a key={link.label} className="account-action" href={link.href} target="_blank" rel="noopener noreferrer">
            <Icon name={link.icon} />
            {link.label}
          </a>
        ))}
        <span className="account-divider" />
      </>
    );
  }
  return (
    <nav className="help-links" aria-label="Help">
      {links.map((link) => (
        <a key={link.label} href={link.href} target="_blank" rel="noopener noreferrer">
          <Icon name={link.icon} size={13} />
          {link.label}
        </a>
      ))}
    </nav>
  );
}
