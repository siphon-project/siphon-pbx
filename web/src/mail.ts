// A mail server as a form: the pure half, so it can be tested without rendering anything.
//
// The rules restated here are the server's, which refuses anything else in Rust and again in a database
// constraint. They are here so an administrator is told while typing, not after submitting: a connection
// without protection only to a loopback address written out, and a password only with its user name.

import type { MailInstanceDefault, MailSecurity, MailTransport, MailTransportSettings } from "./api/types";
import { isLoopback } from "./voiceBot";

/** The server as the form holds it. */
export interface MailForm {
  host: string;
  port: string;
  security: MailSecurity;
  username: string;
  /** Write-only: blank keeps the stored one for the same user name. */
  password: string;
  fromAddress: string;
  fromName: string;
}

/** The usual port for each kind of protection: submission with STARTTLS, implicit TLS, a local relay. */
export const DEFAULT_PORTS: Record<MailSecurity, number> = { starttls: 587, tls: 465, plain: 25 };

/** What each kind of protection is called in the form. */
export const SECURITY_LABELS: Record<MailSecurity, string> = {
  starttls: "STARTTLS (required)",
  tls: "TLS from the start",
  plain: "None — a relay on this machine only",
};

export function blankMailForm(): MailForm {
  return {
    host: "",
    port: String(DEFAULT_PORTS.starttls),
    security: "starttls",
    username: "",
    password: "",
    fromAddress: "",
    fromName: "",
  };
}

/** The form for a server already set. The password is never sent back, so it starts blank. */
export function mailForm(stored: MailTransport | null): MailForm {
  if (!stored) return blankMailForm();
  return {
    host: stored.host,
    port: String(stored.port),
    security: stored.security,
    username: stored.username ?? "",
    password: "",
    fromAddress: stored.from_address,
    fromName: stored.from_name ?? "",
  };
}

/** A host with an IPv6 address's brackets taken off, as the server stores it. */
function bareHost(host: string): string {
  return host.trim().replace(/^\[/, "").replace(/\]$/, "");
}

/**
 * What is wrong with the form, in the order an administrator would fix it. Empty when it may be saved.
 * `hasStoredPassword` says whether a password is stored, which a blank one keeps.
 */
export function mailProblems(form: MailForm, hasStoredPassword: boolean): string[] {
  const problems: string[] = [];
  const host = bareHost(form.host);
  if (!host) problems.push("Give the mail server's host name, such as smtp.example.com.");
  else if (/\s/.test(host)) problems.push("A host name has no spaces in it.");
  // One colon is a name or an IPv4 address with a port on it; an IPv6 address has several.
  else if (host.split(":").length === 2) problems.push("Give the host on its own; the port is a setting of its own.");
  const port = Number(form.port);
  if (!/^\d+$/.test(form.port.trim()) || port < 1 || port > 65535)
    problems.push("The port is a number between 1 and 65535: usually 587 with STARTTLS, or 465 with TLS.");
  if (host && form.security === "plain" && !isLoopback(host))
    problems.push(
      "Without protection, the password and every message would cross the network in clear text. Use STARTTLS or TLS, or run a relay on this machine and reach it over 127.0.0.1.",
    );
  const username = form.username.trim();
  if (!username && form.password) problems.push("A password needs the user name it belongs to.");
  if (username && !form.password && !hasStoredPassword)
    problems.push("Give the password the mail server signs this user in with.");
  if (/[\r\n]/.test(form.password)) problems.push("The password has a line break in it; check what was pasted.");
  if (!/^[^@\s]+@[^@\s]+\.[^@\s]+$/.test(form.fromAddress.trim()))
    problems.push("Give the address mail is sent from, such as pbx@example.com.");
  return problems;
}

/** The settings the form sends. A blank password keeps the stored one. */
export function mailSettings(form: MailForm): MailTransportSettings {
  const username = form.username.trim();
  return {
    host: bareHost(form.host),
    port: Number(form.port),
    security: form.security,
    username: username || null,
    password: username && form.password ? form.password : null,
    from_address: form.fromAddress.trim(),
    from_name: form.fromName.trim() || null,
  };
}

/** Where a server is, as a sentence names it: `host:port`, with an IPv6 address in brackets. */
export function serverAddress(server: { host: string; port: number }): string {
  return server.host.includes(":") ? `[${server.host}]:${server.port}` : `${server.host}:${server.port}`;
}

/** The instance default, as a sentence names it to an organisation. */
export function describeInstanceDefault(fallback: MailInstanceDefault): string {
  return `${serverAddress(fallback)}, from ${fallback.from_address}`;
}
