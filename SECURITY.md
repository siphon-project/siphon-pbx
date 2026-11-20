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
- **An operator token is the operator, within its scopes, at the operator address only.** It can create
  organisations and set them up, manage the deployment's voice bot, read and set an organisation's trunks, and
  read and set its extensions and their SIP credentials, lead its numbers to its flows and give it the default
  flow (`docs/integrator-api.md`), and nothing else: no token
  enters an organisation, reaches its calls,
  recordings, transcripts or voicemail, manages operators, sessions or tokens, or reaches the mail server,
  the brand, the System view, the audit log or the captures. **No token reaches an organisation's secrets
  unless it carries a secret scope**, and there are two: `trunks:secrets` lets a token set,
  replace or clear a trunk's password and move a trunk that holds one, so it is issued separately from
  `trunks:write`, which cannot; `extensions:credentials` lets a token issue, rotate and revoke an extension's SIP
  credential, which `extensions:write` cannot reach by any route. A password is write-only; no answer returns it. A route nobody classified is
  closed to tokens. A request carrying a token is decided by the token alone, never by a cookie beside it;
  one with an `Origin` is refused. Every change made with one is audited under the operator and the token,
  and every refusal of a known token is audited too. Only a SHA-256 of it is stored.

## Roles inside an organisation

- **An organisation's users are administrators or members.** An administrator sets the organisation up
  and manages its people. A member reaches the voicemail of the extensions they hold and of the shared
  mailboxes an administrator gave them, their own calls, and their own account (password, two-step
  sign-in, passkeys), and nothing else.
- **A member's calls are the ones that were theirs:** placed by an extension they hold, rung on one, or
  ended in a mailbox they may see. Who placed a call is taken from the connection its INVITE arrived on,
  never from anything the caller wrote, and only for a phone of the organisation the call belongs to, so a
  phone of another organisation dialling in is nobody's here. **What was said on a call** (its transcript
  and summary) is narrower: a member whose phone only rang while a colleague answered sees the call, marked
  missed, and gets 404 for what was said, the same answer as a call with no transcript. Which phone answered
  is read from the call's legs and never from its outcome, which can name a guess.
- **Default-deny.** Every API route of an organisation refuses a member with 403 `admin_only` unless it was
  explicitly opted in; a route added later is an administrator's unless somebody decides otherwise. The
  routes a member is let into filter what they return in the database query itself, and answer a mailbox
  or message that is not theirs with 404, exactly as one that does not exist, so nothing says it is there.
  API tokens and `/mcp` belong to the organisation, not to a person, and only an administrator issues one.
- **Roles are read with every request**, so a promotion, a demotion or a removal takes effect on the
  user's very next request, in the session they already have.
- **An organisation always keeps an administrator.** Demoting or removing the last one is refused, and so
  is removing yourself. Both, and a check that whoever asks is still an administrator, are made under one
  database lock per organisation, so two administrators demoting each other at the same moment leave one.
- **An invite is a one-time link, shown once**, valid for seven days on the organisation's own hostnames
  only, and emailed to the invited address when a mail server is set up (see Outbound email). Only a hash
  of its token is stored, and the token travels in a request body rather than a URL when
  it is read or accepted. Inviting the same address again makes an earlier link stop working, and an
  administrator can withdraw one.
- **Removing a user ends every session of theirs at once** and deletes their second factor and passkeys.
  The extensions they held stay, with their phones and mailboxes, held by nobody. Invites, joins, role
  changes, removals and who holds an extension are in the organisation's audit log.
- **An operator acting as the organisation is not a member.** It reads what an administrator reads; issuing
  or withdrawing an invite is refused to it (`secret_in_a_view`, a link outlives the session), and so is
  removing a user (`destructive_in_a_view`).

## Several operators

- **Every operator can do everything an operator can**, including inviting and removing other operators.
  There are no operator roles, so invite only people you would trust with every organisation's calls.
- **An invite is a one-time link, shown once**, valid for 48 hours at the operator address only, and
  emailed to the invited address when the instance's default mail server is set up (see Outbound email).
  Only a hash of its token is stored, and the token travels in a request body rather than a URL when it is read
  or accepted. Inviting the same address again makes an earlier link stop working, and removing the
  operator who issued a link makes it stop working too.
- **Nobody removes themselves, so at least one operator always remains**, even when two remove each other
  at the same moment. Both refusals are checked under one database lock.
- **Removing an operator ends every session of theirs at once**, including any session they held inside
  an organisation, and deletes their second factor and passkeys. Invites, joins and removals are in the
  operator's audit log.

## An operator acting as an organisation

An operator can enter an organisation from the operator console and act as it. This crosses the boundary
every other rule above keeps, so it is built to be bounded, attributable and visible rather than quiet.

- **It is a session of its own, not a session of the organisation's.** The console makes a one-time link,
  which is opened on the organisation's own hostname and exchanged there for a session in a cookie of its
  own (`siphon_pbx_view`, `__Host-` prefixed over HTTPS). It can neither overwrite nor be mistaken for a
  real session in the same browser, and it is looked up against the organisation the host belongs to, so
  carrying it to another organisation's hostname finds nothing.
- **Bounded in time, twice.** The link lasts five minutes and works once; only a hash of it is kept, and
  spending it removes it. The session lasts 30 minutes.
- **It cannot outlive the way in that made it.** Both the link and the session are tied by foreign key to
  the operator session they were made in, so signing out of the console, that session expiring, or a
  password reset (which ends every session of the account) ends them too. A password change ends every
  *other* session and keeps the one it was made in, so a session opened from that one survives it, which is
  deliberate: changing your own password should not throw you out of what you were doing.
- **Every change is in the organisation's own audit log as the operator**, with the operator's own account
  id and name (`actor_kind = 'operator'`), never against one of the organisation's users. An organisation
  reading its own log can tell a change it did not make from one it did.
- **Three things are refused even so**, server-side: by which extractor each handler takes, and for the
  three records whose secret is only part of them, by a check on the change being asked for and on what
  the record already holds.
  Each answers 403 with its own code, so the console can show the control as unavailable rather than let it
  fail:
  - `destructive_in_a_view` — deleting anything. A deletion is what nobody can undo afterwards.
  - `secret_in_a_view` — issuing, rotating or revoking a credential or a secret: a phone's SIP password, a
    provisioning link, an API token, a trunk's password, an AI provider's key, a voice bot's secret.
    These are the ones that would let an operator act as the organisation **after** the session ended,
    outside all of this.

    **A trunk, an AI provider or a voice bot that holds a stored secret cannot be changed at all**, and
    answers the same code. Its host, port, transport, base URL or kind decide where that secret is sent
    next, so keeping the secret while moving the record would hand it to a host the operator chose at the
    next registration or generation. The whole record is closed rather than a list of the fields that move
    it, so a field added later cannot reopen the path by being left off such a list. The check runs inside
    the write, against the row it has locked, so it cannot be raced by the organisation storing a secret at
    the same moment. The same record holding **no** secret stays an operator's to change, which is what
    leaves a carrier known by its network, or a provider without a key, fixable from inside.
  - `call_content_in_a_view` — opening a voicemail recording, a transcript or a summary. The metadata beside
    them is read: which messages there are, who left them and when, and which calls there were.
- **Visible while it lasts.** A banner on every screen names the organisation and the operator, counts the
  session down and carries the way out. There is no account panel: an operator has no account there, and
  anything about one answers `no_account_in_a_view`.
- **The organisation is not notified**, by decision, and entering writes no audit entry. What is written is
  one server-side line naming the operator, the organisation and the time, so the box's own logs have it.
  A visit that changes nothing therefore leaves nothing in the organisation's log.
- **What an operator reads is not narrowed.** An operator already reads every organisation's calls and
  captured traffic from the console. The carve-outs above are about what a session inside an organisation
  can reach, not a new claim about what an operator can see.

## Outbound email

- **Where mail leaves is configured, never guessed.** The operator may set an instance default at the
  operator address, and an organisation may set its own server, which applies to that organisation alone.
  With neither, nothing is sent and the sender is told so; mail is never dropped in silence.
- **The SMTP password is sealed and write-only**, like a trunk's: sealed under the master key and bound to
  its row, it goes in a request body and never comes back out in one. A server as read back says only
  whether it has one. An organisation sees the instance default's address and sender so it knows where its
  mail goes, never the operator's user name or password.
- **Protection is enforced.** STARTTLS is required, never opportunistic, so a server or a network in between
  that does not offer it gets neither the password nor the message. Implicit TLS is the other choice. A
  connection without protection is refused to anything but a loopback address written out (a relay on the
  same host), in the server's code and again by a database constraint. Certificates are always checked
  against the bundled Mozilla roots; there is no setting to skip that.
- **An operator acting as an organisation follows the rule for every record holding a secret.** They may
  not set a password, and a server that holds one cannot be changed by them at all (`secret_in_a_view`):
  moving the host while the stored password is kept would send that password to whichever server the
  operator named. A server holding no password stays theirs to change. Sending a test is always refused to
  them, since it signs in and sends as the organisation, and removing the server is `destructive_in_a_view`.
- **A test message is fixed text.** "Send a test" chooses only the recipient, so it cannot be used to put
  arbitrary content into someone's inbox. Changes to the settings are in the audit log, named by host and
  port; the test itself is logged on the server, not audited.
- **Voicemail audio leaves the box by email only when a mailbox is set to attach it.** Every mailbox starts
  with email off. "Notify only" sends who called, when and for how long, and a link to the web UI, where
  hearing the message still takes a signed-in session; no audio is in it. "Attach the recording" sends the
  recording itself, which then sits in every mailbox and mail server it passes through, and the form says
  so. It goes only to the people the mailbox belongs to (the holder of its extension, or the members of a
  shared mailbox), never to an address typed into the mailbox, so the setting cannot be used to send
  recordings anywhere else. An operator acting as the organisation may change it like any other ordinary
  setting: it holds no secret and sends nothing to the operator.
- **An invite's one-time link also travels by email when a mail server is set up.** It goes to the invited
  address and nowhere else, through the organisation's own server for an invite to that organisation and
  through the instance default for what an operator issues. What that means: until the link is opened it
  is as safe as that mailbox and every mail server between here and it, and whoever reads the mail first
  can take the account. The bounds are the ones a link already had: it works once, expires (seven days, or
  48 hours for an operator), is good only on the hostname it was made for, and inviting the address again
  or withdrawing the invite voids it. An opened link shows on the Users or Operators page as an account
  nobody expected, and the join is in the audit log. Connection protection is the same as for any other
  mail (required STARTTLS, TLS, or loopback), and with no server set up nothing is sent and the link is
  only shown, as before. For an operator invite, which opens every organisation's calls, consider reading
  the link out over another channel and leaving the default server unset if that mailbox is not trusted.
- **The link is still never stored.** It is emailed inside the request that makes the invite and then
  forgotten; only the token's hash is kept. There is no queue and no retry holding it, no endpoint that
  sends it again, and it is written to neither the audit log nor the server's log. A failed or timed-out
  email (bounded at 15 seconds) never undoes the invite: the answer carries the link and what the mail
  server said, without the token in it.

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
- **Sealed where they have to be read back.** A trunk's password, an SMTP password or an authenticator app's secret is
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
- **Six secrets, created once and never changed.** `init-secrets` writes the database password, the control
  token siphon-pbx presents to siphon-sip, the secret siphon-sip presents to the media engine, the password
  of the read-only login role siphon-sip's credential backend connects as, the token siphon-sip's REGISTER
  script pushes registration state with, and the bearer token siphon-pbx presents on siphon-sip's admin API.
  Running it again keeps every one of them.
- **siphon-sip's configuration file is written 0600 and holds three secrets in the clear**, because
  siphon-sip reads a secret only as a literal or from its environment: the control token, the media engine
  secret and the admin token. It is written to a volume only siphon-sip mounts, owned by root, and an
  operator never opens it.

  **The admin token is deliberately a literal and not a `${VAR}` reference.** siphon-sip does expand
  environment variables in its configuration, and using that here would be worse than a literal: an unset or
  misspelled variable expands to the **empty string**, an empty token is treated as no authentication at all,
  and the admin API would silently revert to fully open — every registration, every live call and every
  blocked source readable by anything that can reach the port. There is no `token_file` option to use
  instead, and siphon-pbx's renderer refuses any value containing `${`.
- **The admin API is bound to loopback and published nowhere**, reachable only by the containers that share
  siphon-sip's network namespace, and `auth.protect_reads` is set. Without that one field a token gates only
  the mutating routes: siphon-sip's default is that reads stay open.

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
