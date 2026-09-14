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

## Secrets at rest

- **Hashed where they only have to be checked.** Sign-in passwords are PBKDF2 hashes, phone passwords
  are kept as their digest HA1 values, and session, invite and API tokens as SHA-256.
- **Sealed where they have to be read back.** A trunk's password or an authenticator app's secret is
  sealed with AES-256-GCM under the master key, with the table, the column and the row it is stored in
  bound to it as additional data. An altered value does not open, and neither does one copied into
  another row or column.
- **The master key is a file, never a database row.** `init-secrets` creates it once, 0600 and owned
  by the user siphon-pbx runs as, so the other containers that mount the secrets volume cannot read
  it. A dump of the database alone opens no sealed secret.
- **Losing the key loses what was sealed under it.** Nothing opens a sealed secret without its key.
  Back the key up with the database, but keep the two copies apart: together they are as good as the
  secrets in plain text.
- **No key, no sealed secrets.** siphon-pbx starts without a master key and says so in its log; what
  would be sealed is refused rather than stored in the clear.

## Supply chain

Dependencies are gated on every pull request with `cargo-deny` (bans, licences,
sources) and audited against RustSec advisories on a schedule.
