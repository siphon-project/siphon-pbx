// Microsoft Teams Direct Routing as the console shows it: the names Microsoft is given and the commands run
// in Microsoft 365, built in one pure place so they can be tested.
//
// The server decides what is accepted (`teams::check_label`, `teams::check_number`); the two readers here
// only say why a value would be refused before it is sent, and agree with the server's tests.

import type { TeamsConnection, TeamsDeployment } from "./api/types";

const LABEL = /^[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?$/;

/** An organisation's subdomain label as the server stores it (one lower-case DNS label), or null. */
export function toTeamsLabel(text: string): string | null {
  const label = text.trim().toLowerCase();
  return LABEL.test(label) ? label : null;
}

/** A Teams user's number as the server stores it: `+` and 2 to 15 digits, the first not 0, with the
 *  separators RFC 3966 allows (`-`, `.`, `(`, `)`) removed. A space is not one of them. */
export function toTeamsNumber(text: string): string | null {
  const trimmed = text.trim();
  if (!trimmed.startsWith("+")) return null;
  const digits = trimmed.slice(1).replace(/[-.()]/g, "");
  return /^[1-9][0-9]{1,14}$/.test(digits) ? `+${digits}` : null;
}

/** `<label>.<base>`: the domain and the derived trunk an organisation is in Teams. */
export function derivedTrunk(label: string | null, base: string | null): string | null {
  return label && base ? `${label}.${base}` : null;
}

/** The names the SBC certificate must carry. A wildcard covers exactly one label, so it does not cover the
 *  base, which is what Microsoft's OPTIONS and the carrier trunk use. */
export function certificateNames(base: string): string[] {
  return [base, `*.${base}`];
}

/** The carrier trunk, run once in the carrier's own Microsoft 365 tenant. */
export function carrierCommand(deployment: TeamsDeployment): string | null {
  if (!deployment.sbc_fqdn) return null;
  return `New-CSOnlinePSTNGateway -FQDN ${deployment.sbc_fqdn} -SIPSignalingPort ${deployment.port} -ForwardPAI $true`;
}

/** The organisation's derived trunk added to one of its voice routes. `<route>` is the route's name. */
export function voiceRouteCommand(fqdn: string): string {
  return `Set-CsOnlineVoiceRoute -Identity <route> -OnlinePstnGatewayList @{add="${fqdn}"}`;
}

/** A bound number given to the Teams user as their Direct Routing number. `<user>` is the user. */
export function numberCommand(number: string): string {
  return `Set-CsPhoneNumberAssignment -Identity <user> -PhoneNumber ${number} -PhoneNumberType DirectRouting`;
}

/** One thing the organisation does in its own Microsoft 365 tenant. */
export interface CustomerStep {
  title: string;
  detail: string;
  /** What to run in Teams PowerShell, when there is one line for it. */
  command?: string;
}

/** What the organisation does in its own Microsoft 365 tenant, with its own values filled in. Empty until
 *  the operator has connected it, since every step names its derived trunk. */
export function customerSteps(connection: TeamsConnection): CustomerStep[] {
  const fqdn = connection.fqdn;
  const base = connection.sbc_fqdn;
  if (!fqdn || !base) return [];
  const example = connection.lines[0]?.number ?? "+15550100";
  return [
    {
      title: `Add the domain ${fqdn}`,
      detail:
        `Microsoft 365 admin center, Setup > Domains > Add domain. Microsoft shows a TXT record (MS=ms…) to ` +
        `prove the domain is yours; it belongs in the DNS of ${base}, which your operator runs, so send it to ` +
        `them and verify once it is published.`,
    },
    {
      title: "Activate it",
      detail:
        `Give at least one Teams-licensed user or resource account a sign-in name in ${fqdn}, such as ` +
        `teams@${fqdn}. Microsoft does not use the domain for Direct Routing until it has one.`,
    },
    {
      title: "Add it to a voice route as a derived trunk",
      detail:
        `Teams admin center, Voice > Direct Routing > Voice routes: add ${fqdn} with "Add SBC as derived ` +
        `trunk", or in Teams PowerShell:`,
      command: voiceRouteCommand(fqdn),
    },
    {
      title: "Give each Teams user their number",
      detail:
        "The number bound to their extension below, as a Direct Routing number, and a voice routing policy " +
        "that contains that route. For example:",
      command: numberCommand(example),
    },
  ];
}
