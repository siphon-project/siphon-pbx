# Security Policy

## Reporting a vulnerability

**Please do not report security vulnerabilities through public GitHub issues,
discussions, or pull requests.**

Report privately through either channel:

- **Preferred:** GitHub [private vulnerability reporting](https://github.com/siphon-project/siphon-pbx/security/advisories/new)
  — the **"Report a vulnerability"** button on the repository's **Security** tab.
- **Alternative:** reach the maintainer through
  [Real Time Telecom B.V.](https://realtime-telecom.nl).

Please include enough detail to reproduce: affected version or commit, a
description of the issue and its impact, and a proof of concept or steps to
trigger it where possible.

## What to expect

- **Acknowledgement** of your report within a few business days.
- An assessment and, for confirmed issues, a **coordinated-disclosure timeline**.
- Credit in the release notes and advisory when a fix ships, unless you prefer to
  remain anonymous.

## Supported versions

siphon-pbx is pre-release. Security fixes ship in the latest commit on `main`
until the first tagged release.

## Organisations on one siphon-pbx

- **The Host header picks the site, not the permissions.** Any client can send any Host. The host
  decides which organisation's accounts a sign-in is checked against and which organisation's sessions
  a cookie is looked up in; a session is bound to its organisation in the database, so on another
  organisation's hostname it is simply not found, and an operator's session works only at the
  operator address.
- **Cookies stay on their host.** Session cookies are host-only, HttpOnly and SameSite=Strict, and over
  HTTPS they carry the `__Host-` prefix, so another hostname under the same domain can neither read
  nor plant one.
- **Captured traffic follows the call.** An organisation reads the SIP and RTCP of the calls its own
  flows took, from shortly before each call reached the flow; only the operator reads the rest.
- **Behind a reverse proxy, pass Host through unchanged.** A proxy that rewrites Host to one name makes
  every request look like that one site.

## Supply chain

Dependencies are gated on every pull request with `cargo-deny` (bans, licences,
sources) and audited against RustSec advisories on a schedule.
