# Deploying to a server

The stack from [Getting started](getting-started.md) is built up in compose layers: HTTPS in front of it,
siphon-sip and siphon-rtp beside it to take calls, and host networking for production. This page goes
through each, then how siphon-pbx captures every call and where its metrics are.

## Shipping a build

A Rust release build wants more CPU and memory than a small VPS usually has, so build the image where
you are and ship it:

```sh
./deploy/deploy-remote.sh pbx.example.com          # deploys origin/main
./deploy/deploy-remote.sh user@198.51.100.7 v1.2.3 # deploys a tag
```

It builds a clean checkout of the committed ref, copies the image and the deploy files over, backs the
database up, starts the stack and waits for telephony to come up. Nothing is built on the far end, and
your working tree is never deployed: only what is committed.

The server keeps its own `deploy/.env`, which holds its address and its settings and is never part of
what is copied, so a deploy cannot overwrite it. The script's header lists what to put in it the first
time, and refuses to run without it.

That file also decides whether the voice runtime is deployed. When its `COMPOSE_FILE` names
`docker-compose.voice.yml`, the script builds the runtime image as well and ships it whenever the server
does not already hold that build; when it does not, nothing about the runtime is built or copied.

It will tell you rather than let you find out later that the media engine publishes amd64 images only, so
an arm64 host cannot run this stack. Starting re-renders the SIP service's configuration but restarts the
SIP service only when that configuration changed (a new address, the brand's SIP product, the APIBAN key, a
trunk's networks), since a restart drops the registrations it holds and the calls in progress. A deploy
that changes only the application leaves it running.

Rolling back is retagging the previous image and starting again, which the script prints when it
finishes. A release that applied a database migration may need its dump restored as well, and the
script says so when migrations ran.

## HTTPS

`deploy/docker-compose.tls.yml` puts Caddy in front of siphon-pbx, on ports 80 and 443:

```sh
cd deploy
export SIPHON_PBX_PUBLIC_URL=https://pbx.example.com   # the operator address
export SIPHON_PBX_PORT=127.0.0.1:8080                  # plain HTTP on loopback only
docker compose -f docker-compose.yml -f docker-compose.tls.yml up -d
```

Point each name at the machine, keep ports 80 and 443 open to everyone, and a name gets its certificate
from Let's Encrypt the first time a browser opens it. Only the operator address and the hostnames
organisations have get one: Caddy asks siphon-pbx before every issuance, so a hostname added in the
console needs nothing else, and a name someone else points at the machine gets nothing. Keep
siphon-pbx's own port on loopback as above, so no password is ever typed over plain HTTP. On a closed
network, `SIPHON_PBX_CERTIFICATE_ISSUER=internal` issues from Caddy's own authority instead; its root is
`caddy/pki/authorities/local/root.crt` in the `caddy-data` volume, for the browsers that should trust
it. The overlay goes on top of the telephony stack below as well, and `deploy/e2e/tls.sh` runs the two
together.

## Taking calls

`deploy/docker-compose.telephony.yml` adds siphon-sip and siphon-rtp on top of the stack above, each pinned
by digest to the release this one was tested with:

```sh
cd deploy
export SIPHON_PBX_SIP_ADDRESS=192.0.2.10    # the host phones and trunks reach this machine at, no port
docker compose -f docker-compose.yml -f docker-compose.telephony.yml up -d
docker compose -f docker-compose.yml -f docker-compose.telephony.yml run --rm --no-deps telephony-ready
```

Run the probe with `--no-deps` after `up`. Without it, `compose run` starts the dependencies again under
a configuration hash of its own and recreates siphon-sip, which drops every phone's registration.

siphon-sip takes SIP on port 5060 (`SIPHON_PBX_SIP_PORT` publishes another) and hands every call to
siphon-pbx, which runs the live flow of the dialled number, the Request-URI's user part. siphon-pbx
writes siphon-sip's configuration itself, so there is nothing to edit. What a call can do today
is at the top of that file, and `deploy/e2e/telephony.sh` checks it against the running stack with
SIPp.

Media takes a bounded UDP window, 30000-30063 by default and moved with `SIPHON_PBX_MEDIA_PORT_MIN` /
`SIPHON_PBX_MEDIA_PORT_MAX`. The stack publishes exactly those ports and the engine allocates from
them, so open the same window in the host firewall. Each published port costs a `docker-proxy`
process of its own unless the daemon runs with `"userland-proxy": false`, which is what a window
wider than a few dozen ports wants.

`SIPHON_PBX_APIBAN_KEY` is optional and normally unset. Set it and siphon-sip polls the APIBAN community
blocklist, refusing the sources on it before their SIP is parsed, which is the one abuse control that does
not have to watch a source misbehave first. Unset, no such block is written and the other controls are
unchanged. It needs no kernel capability, because the refusal is enforced in userspace (the opt-in
[kernel firewall](#dropping-banned-sources-in-the-kernel) moves the drop into the kernel), and it can never
catch a configured carrier: an exempt trunk network is exempt from the feed as well as from the guards. It is
one key for the machine rather than a per-organisation setting, and changing it rewrites siphon-sip's
configuration, so siphon-sip restarts to read it.

Which trunk networks are exempt. siphon-sip's ban list, rate limit, scanner block and blocklist feed exempt a
trunk's networks for the whole machine, because a carrier never authenticates to us and so can never clear a
score against itself. An organisation's trunk network is exempt as entered only when it is narrow, an IPv4 `/24`
or an IPv6 `/48` or longer. A wider one (an organisation may enter one up to a `/16` or a `/32`) still routes to
its trunk, but is exempt only once the operator approves it, or a network holding it, under **Security →
Carrier networks** (`/operator/security/carrier-networks`, the console session's alone). The exemptions are
rendered with siphon-sip's configuration, so an approval or a withdrawal takes effect at the next `docker compose
up -d` (a siphon-sip re-render, which siphon-sip reloads without a restart), as a new trunk network always has. An upgrade drops a wide trunk network from the exemptions until it is
approved: check that list after upgrading.

`SIPHON_PBX_SIP_CREDENTIALS_DATABASE` is optional and normally unset. It names where siphon-sip reads the
SIP credentials it checks a REGISTER against, as `host:port/database` (default `postgres:5432/siphon_pbx`),
so a node's siphon-sip can read a replica or another database server. The role and its password stay the
stack's own, and the connection is plaintext, because that is what siphon-sip's credential backend speaks.

`deploy/docker-compose.host.yml` is the other shape, and the one to deploy: every service binds the
machine's own network namespace instead of publishing into it. There is no `docker-proxy` and no
address translation in front of the media, so the window costs nothing and defaults to 1000 ports —
250 relayed calls at two ports a leg. Add it last:

```sh
docker compose -f docker-compose.yml -f docker-compose.telephony.yml -f docker-compose.host.yml up -d
```

With the TLS proxy, add `docker-compose.tls-host.yml` after `docker-compose.tls.yml`: Caddy's
host-mode override lives there so that a stack composed without the proxy does not inherit a Caddy
with no image behind it. The voice runtime is the same: with `docker-compose.voice.yml`, add
`docker-compose.voice-host.yml` last, or the runtime stays in a namespace the engine cannot reach.

Only what a phone, a carrier or a browser must reach binds a public address: SIP, the media window,
and 80/443/5061 from the TLS layer. Everything else — the console, the control plane, the metrics, the
database — binds loopback and says so in that file. Because it takes the machine's real ports, one
stack fits per machine: it will refuse to bind next to anything already on 5060, 8080 or 9090.

## Dropping banned sources in the kernel

siphon-sip bans abusive sources in userspace by default: it refuses them when they connect, before any SIP is
parsed, but their packets still reach its socket. The `docker-compose.kernel-firewall.yml` layer, with
`SIPHON_PBX_SIP_KERNEL_FIREWALL=on` in `deploy/.env`, has siphon-sip also program those bans into nf_tables,
so the kernel drops the packets first. It is off by default and changes nothing until you add both.

```sh
# deploy/.env, added after the telephony layer (and the host layer, if you use it)
COMPOSE_FILE=docker-compose.yml:docker-compose.telephony.yml:docker-compose.host.yml:docker-compose.kernel-firewall.yml
SIPHON_PBX_SIP_KERNEL_FIREWALL=on
```

The layer gives siphon-sip `CAP_NET_ADMIN` (and nothing else does), and turns the variable on for
init-telephony, which then writes `security.firewall: {}` into siphon-sip's configuration. Any value other
than `on` or `off` stops init-telephony. siphon-sip does not apply that block on a reload, so enabling or
disabling it restarts siphon-sip, and a restart drops the registrations it holds in memory until each phone
refreshes. Without the capability siphon-sip logs `kernel firewall (nf_tables) unavailable` and carries on
with its userspace bans.

**What is in the sets.** `table inet siphon` holds two sets, `banned4` and `banned6`, each element with the
expiry of the ban it mirrors (30 minutes for a failed-authentication ban, longer while the source keeps
going, and up to 6 hours in all). They hold the sources banned by `failed_auth_ban`: wrong credentials,
non-SIP bytes on a stream transport, a scanner `User-Agent` over TCP or TLS, repeated TLS failures. When
`SIPHON_PBX_APIBAN_KEY` is set they also hold the community blocklist, for the feed's own 7 days. They do
**not** hold sources dropped by `rate_limit`: at the pinned version that limiter works inside siphon-sip and
is not mirrored to the kernel. A trunk's network, an S-CSCF, the TLS proxy and a cluster peer are in
`security.trusted_cidrs`, are never banned and so never enter a set.

**How far a drop reaches.** It is one rule in the input hook of the namespace siphon-sip runs in, and it
matches the source address alone:

- In the host shape that namespace is the machine's, so a banned source loses every port: SSH, the
  console, 443 and SIP alike. That includes an address you administer the machine from, if a phone behind
  the same NAT keeps failing authentication. Nothing exempts such an address by itself (only trunk, S-CSCF,
  proxy and cluster networks are trusted), so keep a way in that does not depend on that address, such as a
  console on the provider's side, before you turn this on.
- In the telephony shape it is `telephony-net`'s namespace: SIP, media and the console's 8080, but not the TLS
  proxy's 443, which is on the stack's own bridge.

**Looking and unbanning.** Run `nft` where siphon-sip's namespace is: on the host in the host shape, and in
the bridge shape inside `telephony-net`'s, for example
`sudo nsenter --net=/proc/$(docker inspect --format '{{.State.Pid}}' <telephony-net container>)/ns/net nft ...`.

```sh
nft list set inet siphon banned4                              # who is banned, and until when
nft delete element inet siphon banned4 { 192.0.2.1 }          # lift one address (use banned6 for IPv6)
nft flush set inet siphon banned4; nft flush set inet siphon banned6   # lift everyone
```

These remove the kernel entry only. siphon-sip's own ban stays until it expires and still refuses that
source when it connects. To lift both together use siphon-sip's admin API, which clears the userspace ban and
the kernel element in one step: `DELETE /admin/bans/<address>` on its admin listener (loopback, with the admin
token from the secrets volume).

**A host firewall manager must leave `table inet siphon` alone.** siphon-sip owns it and recreates it if a
ruleset reload deletes it, but a tool that flushes the whole ruleset (`nft flush ruleset`, or a manager that
rewrites it on every change) removes every ban from the kernel until siphon-sip next programs the table, and
the userspace bans carry the load in between. Keep the table out of the manager's scope, or have it
reload only its own tables. Turning the feature off later leaves the table where it is, since siphon-sip
never deletes one it finds: remove it with `nft delete table inet siphon`, or recreate the namespace.
## Requiring a second factor

A person can set up an authenticator app (with recovery codes) or a passkey for their own account, and
nothing makes them. Three settings change that, in the environment or in the YAML file under `second_factor`
([the reference](configuration.md#second-factor)):

- `SIPHON_PBX_REQUIRE_SECOND_FACTOR_OPERATORS=true` requires one of every operator.
- `SIPHON_PBX_REQUIRE_SECOND_FACTOR_ORGANISATIONS=true` requires one of every user of every organisation. No
  organisation can turn that off. Without it, an organisation's administrator can still require it of their
  own organisation in Settings (Two-step sign-in), and turn it off again; the users page shows who has a
  factor.
- `SIPHON_PBX_SECOND_FACTOR_GRACE_DAYS` (default 14, 0 allowed) is how long an account has to set one up.

**What happens.** An account that has a factor is not affected. One that has none keeps working for the grace,
and the console shows a notice with the date, which can be dismissed for the session. The grace runs from the latest of when the account was made, when the switch
was turned on and when its organisation turned the requirement on, so turning the switch on never locks
anybody out the same minute (unless the grace is 0). After that, the account's session is restricted to
setting a factor up and signing out: every other request answers 403 `second_factor_enrolment_required`, and
the console shows an enrolment screen with the authenticator app, a passkey and sign out, and nothing else. The restriction is decided with every request, so turning a switch on
reaches sessions already open, and enrolling lifts it on the very next request with no new sign-in. Turning
a switch off and on again starts the grace again.

**What counts.** A confirmed authenticator app, or a passkey made for the address the account's passkeys are
made for now (a passkey made for an address the console no longer answers on is not usable, so it does not
count). A passkey sign-in is itself a second factor, so it is not asked for another.

**What is exempt.** A user who signs in through their organisation's identity provider is not restricted, since
the provider is where the factor is asked for. The same user signing in with a password is. API tokens,
operator tokens and SIP registrations have no second factor to ask for and are not touched.

**Keeping one.** While a factor is required of an account, it cannot turn off its authenticator app unless it
has a passkey, nor delete its last passkey unless the app is on (409 `second_factor_required`). An
administrator who turns the requirement on for their organisation needs a factor of their own first (409
`enrol_first`), or their own session would be restricted the day their grace ran out.

**When someone loses their device.** Where siphon-pbx runs:

```sh
docker compose run --rm --no-deps siphon-pbx operator reset-second-factor --organisation office.example.com member@example.com --as operator@example.com
docker compose run --rm --no-deps siphon-pbx operator reset-second-factor --operator lost@example.com --as operator@example.com
```

It removes the account's authenticator app, recovery codes and passkeys and ends its sessions, and is
recorded in the audit log (`second_factor.reset`) against the operator `--as` names. Their password stays.
Where a factor is required and their grace is over, they sign in to a session that can set one up and nothing
else. An organisation's administrator sees in the users list who has a factor and who has not, and cannot
reset one: that stays with whoever can run the command.

## Locking accounts and ending idle sessions

**Lockout.** Ten wrong passwords for one account within 15 minutes lock password sign-in for that account for
15 minutes. They are counted in the database against the account (an organisation's user by organisation and
address, an operator by address), so it does not matter which addresses they came from or which node
answered; the per-address throttle stays beside it and counts one address. While locked, the sign-in answers
429 `account_locked` with `Retry-After`, before the password is looked at, so the reply is the same for a
right password, a wrong one and an address that is no account. Passkey and identity provider sign-in keep
working, and so do API and operator tokens. The code of a second factor has its own lock. A lock is written
to the audit log as `account.locked` against the account; an address that is no account is only logged.
The settings are `SIPHON_PBX_ACCOUNT_LOCKOUT_FAILURES`, `SIPHON_PBX_ACCOUNT_LOCKOUT_WINDOW_MINUTES` and
`SIPHON_PBX_ACCOUNT_LOCKOUT_MINUTES` ([the reference](configuration.md#account-lockout-and-idle-sessions)).
To turn the lockout off, set the failures high.

**Unlocking.** Wait for the lock to end, or reset the password where siphon-pbx runs, which also lifts the
lock (the audit entry stays `password.reset`):

```sh
docker compose run --rm --no-deps siphon-pbx reset-password --organisation office.example.com member@example.com
docker compose run --rm --no-deps siphon-pbx reset-password --operator lost@example.com
```

**Idle sessions.** An operator's session ends after 60 minutes without a request
(`SIPHON_PBX_OPERATOR_SESSION_IDLE_MINUTES`, `0` is off). An organisation user's does not end for idleness by
default, so a browser phone waiting for a call is never signed out; set `SIPHON_PBX_SESSION_IDLE_MINUTES` to
opt in. Any request made with the session's cookie counts, including the browser phone's, and an idle session
is answered like an expired one (401). An operator viewing an organisation is using their own session, so
that counts as theirs. API and operator tokens have no session and are not affected.

## Capture

siphon-pbx is also the capture collector: siphon-sip and siphon-rtp send every SIP message and RTCP
report to it over HEP, continuously, so nothing has to be turned on before a call goes wrong. An
organisation's Calls page shows the calls its own flows took; the operator's shows every call, traffic
no flow took included, with the organisation that took each. Both show a call's SIP ladder, what the
RTCP says about how it sounded (loss, jitter, round trip and an E-model score), and offer the whole
call as a pcap. Packets are kept for
`SIPHON_PBX_CAPTURE_RETENTION_DAYS` days (7 by default, 366 at most) in a table partitioned by day, so
retention costs a `DROP TABLE` rather than a delete. OPTIONS keepalives are not stored at all: a trunk
or phone pinging the other end says only that it answered, which the trunk's registration state on the
Trunks page already reports, and on a small deployment it was 38% of every SIP packet stored.

The telephony stack points siphon-sip and siphon-rtp at it already. Anywhere else, both take the
collector as an IP address and a port, not a name:

```yaml
# siphon-sip's siphon.yaml
tracing:
  hep:
    endpoint: "192.0.2.10:9060"
```

```sh
# siphon-rtp
SIPHON_RTP_HEP_COLLECTOR=192.0.2.10:9060 siphon-rtp --control 127.0.0.1:8081
```

## Graphs

The stack includes Prometheus, on <http://localhost:9090> by default. It scrapes siphon-pbx's
`/metrics` (its own listener, reachable on the compose network and published nowhere), and in the
telephony stack siphon-sip's and siphon-rtp's too (`deploy/prometheus.telephony.yml`).
