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

## Forgotten passwords

- **Reset only where siphon-pbx runs.** There is no reset link and no reset by e-mail.
  `siphon-pbx reset-password` runs with the server's own configuration, so only someone who can already
  read the database and the secrets can reset a password, and the new password gives them nothing they
  did not have.
- **A reset ends every way in that the old password opened.** The account's sessions, its pending
  sign-ins and any passkey it was part way through adding end with it. Its two-step sign-in and its
  passkeys stay: forgetting a password is not losing an authenticator.
- **A reset is logged.** It is in the audit log as `password.reset`, under the account itself, with no
  password in it. The new password is printed once and kept nowhere but as its hash.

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

## Passkeys

- **A passkey is both factors, so it is held to what makes it one.** Every ceremony requires the
  authenticator to have verified the user (a fingerprint, a face or a device PIN), not only that someone
  touched it. A passkey then signs in without the password and without the authenticator app's code.
- **Adding a passkey takes the password, as deleting one does.** A passkey outlives the session it was
  added in, so a stolen session cookie alone must not be enough to add one. The password is checked when
  the browser asks for the options, before it makes a passkey, and again when the passkey is stored; a
  wrong one answers 403 and stores nothing.
- **An organisation's passkeys share one relying party ID: its first hostname.** Every passkey of an
  organisation is made for the hostname it was given first (the one an invite opens setup on), whichever of
  its hostnames it was added on, and signs in on all of them. An operator's passkey is made for the operator
  address and signs in only there. An organisation's passkey is only looked up among its own accounts, so a
  passkey of one organisation signs in on no other.
- **The origin is exactly the hostname the answer is sent to, with the scheme and port of the public URL.**
  The authenticator data has to be for the relying party ID, and the origin in the client data has to be the
  origin of the hostname the answer arrived on: another hostname of the same organisation is refused as
  surely as another organisation's. That origin is the hostname with the scheme and port of
  `SIPHON_PBX_PUBLIC_URL`, since behind a reverse proxy siphon-pbx cannot see how the browser reached it.
  Reach every hostname the way the public URL says (`https://` on the same port). A hostname reached another
  way gets passkeys that never verify there, never passkeys that verify for another site.
- **The first hostname lists the origins that may use its passkeys.** It serves `/.well-known/webauthn`, the
  related origins document of WebAuthn Level 3: `{"origins": [...]}` with the origin of each of the
  organisation's hostnames, as `application/json`, revalidated on every use since hostnames come and go. No
  other hostname serves one, nor the operator address. Before a browser uses a passkey on a hostname the
  first hostname is not a domain suffix of, it fetches that document from the first hostname over HTTPS on
  port 443, and uses the passkey only if the page's origin is listed; it may count no more than five
  registrable domains in it. A browser without related origins support refuses such a ceremony, and the
  page says to use the passkey at the first hostname, or the password.
- **The first hostname stays while passkeys are made for it.** Removing it is refused (409, naming the
  passkeys) until their owners have deleted them: a passkey made for a hostname its organisation no longer has
  would sign in nowhere. A passkey made for another relying party ID, such as one added on another hostname
  before an organisation's passkeys shared its first, signs in nowhere and is listed as no longer usable.
- **No attestation is trusted, so none is accepted.** Only registrations without an attestation statement
  are taken, and no authenticator maker is vouched for.
- **A challenge works once, for five minutes, on the hostname it was given on.** A ceremony's challenge is
  32 random bytes kept only as SHA-256, and a refused answer uses it up as surely as a right one. A ceremony
  finishes only on the hostname it was started on: an answer sent to another hostname, even one of the same
  organisation with that hostname's origin, finds no ceremony and is refused as an expired one is.
- **Sign-ins waiting at once are capped.** Asking for sign-in options needs no session and writes a
  ceremony, so at most 1000 may wait at once on an organisation's hostnames, and 1000 at the operator
  address. Past that the request answers 429 without writing anything, with `Retry-After` set to a
  ceremony's five-minute lifetime.
- **A counter that does not go up is refused.** When a passkey's signature counter is not zero and does not
  increase, the sign-in is refused and recorded in the audit log as a possibly copied authenticator.
- **What an authenticator sends is read with limits.** Its CBOR is decoded by a reader capped in size,
  nesting and item count, and a length is checked against the bytes that are there before anything is
  allocated for it.

## Supply chain

Dependencies are gated on every pull request with `cargo-deny` (bans, licences,
sources) and audited against RustSec advisories on a schedule.
