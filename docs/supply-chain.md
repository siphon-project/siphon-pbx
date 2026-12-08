# Supply chain

Two questions get asked about anything that runs in a phone system: what is inside it, and how do
you know it is not vulnerable. This page answers both for siphon-pbx, and says plainly what is not
covered yet.

## Bill of materials

Every release carries a bill of materials of its tagged commit, attached to the
[GitHub release](https://github.com/siphon-project/siphon-pbx/releases) beside the notes:

| Document | Format | Covers |
|---|---|---|
| `siphon-pbx-<tag>.spdx.json` | SPDX 2.3 (JSON) | the Rust crate graph, from `Cargo.lock` |
| `siphon-pbx-<tag>.cdx.json` | CycloneDX 1.4 (JSON) | the same graph, for vulnerability scanners |
| `siphon-pbx-web-<tag>.cdx.json` | CycloneDX (JSON) | the web packages, runtime only, from `web/package-lock.json` |

The release refuses to publish a document that lists no components. Every CI run produces the same
three documents too, without the tag in the name, as the `sbom` artifact of the run.

Two formats for the crate graph because tools differ: SPDX is what most licence compliance tooling
expects, CycloneDX is what Grype, Trivy and Dependency-Track ingest natively.

The web graph is there because the UI is built into the binary rather than served beside it. What
ships is one executable containing both, so a bill of materials that listed only the crates would be
describing half of it.

Generate the same documents from any checkout:

```sh
cargo install cargo-sbom --version 0.10.0 --locked
cargo sbom --output-format spdx_json_2_3 > siphon-pbx.spdx.json
cargo sbom --output-format cyclone_dx_json_1_4 > siphon-pbx.cdx.json

cd web
npm ci --ignore-scripts
npm sbom --sbom-format cyclonedx --omit dev > ../siphon-pbx-web.cdx.json
```

Because both are derived from the lockfiles, a checkout of the same commit produces an equivalent
component list.

## Scanning it

```sh
grype sbom:./siphon-pbx.cdx.json
trivy sbom ./siphon-pbx.cdx.json
```

For continuous monitoring, upload the CycloneDX documents to Dependency-Track, which re-evaluates the
component list as new advisories are filed rather than waiting for another scan.

## Keeping it clean

A bill of materials is a snapshot; advisories keep arriving. Two gates run beside it:

- **`cargo deny check bans licenses sources` on every pull request.** Dependencies must resolve to an
  OSI-permissive licence from an explicit allow-list, and come from crates.io.
- **RustSec advisories weekly and on any change to the dependency set**, in `audit.yml`, so an
  advisory against unchanged code surfaces within a week.

The dependency policy behind those gates: prefer what siphon-sip and siphon-rtp already use, then the
standard library, then a small hand-rolled helper. Adding a package is a decision someone makes, not
a convenience.

One package is used in CI only: `@modelcontextprotocol/client`, the official MCP client, which the
`mcp-client` job drives the MCP endpoint with (`deploy/e2e/mcp-client`). It is pinned by a committed
lockfile and installed with `npm ci --ignore-scripts`, so no install script of it or of what it pulls
in runs. It is never shipped, so it is not in the bill of materials.

The documentation site is built in CI only, by `pages.yml`, with mkdocs-material and its Python
dependencies, every package pinned to an exact version in `docs-build/requirements.txt`. Nothing from it
is in the image or the binary. The site serves the console's own typefaces and brand mark from
`web/public` and fetches nothing from a font or asset service.

## The browser phone

`jssip` 3.13.9, the SIP-over-WebSocket library behind the in-browser phone. The headless end-to-end
test drives a page built from it today (`web/browser-phone.html`, `deploy/e2e/browser.sh`), and the
console's own phone will use the same pin.

- **Publisher.** The JsSIP project (`versatica/JsSIP`), MIT. Two npm maintainers, both of that
  project. 3.13.9 was published on 2026-10-20 and the pin is exact, with the registry's integrity
  hash in `web/package-lock.json`.
- **Install scripts.** None, in JsSIP or in anything it pulls in. Every path that installs the web
  packages runs `npm ci --ignore-scripts` anyway (the web job, the SBOM job, `Dockerfile`, the browser
  test image), so a script a later version adds is not run.
- **Native code.** None: plain JavaScript, no `.node`, no WebAssembly, no `binding.gyp`.
- **Its three dependencies, and what is done about two of them.** `debug` and `events` are a few lines
  of use each, so `web/vite.config.ts` aliases them to files of our own (`web/shims/debug.cjs`,
  `web/shims/events.cjs`, tested in `web/src/browser-phone/shims.test.ts`) and neither is bundled.
  `debug` is the package hijacked in the September 2025 npm compromise (4.4.2); the lockfile holds
  4.4.3 and, aliased, it is installed but never part of the page or of the binary. That leaves
  **`sdp-transform` 2.15.0** (one maintainer, MIT, no dependencies, no scripts) as the only
  transitive package in the bundle. `ms`, which `debug` pulls in, is installed and not bundled.
- **What the SBOM says.** The web bill of materials lists these packages as runtime dependencies,
  because the lockfile does. The bundle holds JsSIP and `sdp-transform` only.
- **Not covered.** No signature or provenance check of the tarball beyond npm's integrity hash.

The browser test image (`deploy/e2e/browser.Dockerfile`) is a test fixture: Debian's `chromium` and
`tshark`, built by the script, never published, holding no secret. The test needs no browser driver and
no npm package beyond the console's own.

## The DNS resolver

`hickory-resolver` 0.26.4 asks for the SRV records of a carrier that publishes no address record, which
`tokio::net::lookup_host` cannot (`crates/siphon-pbx-core/src/trunk_hosts.rs`). It is the same crate siphon-sip
ships, one patch release ahead of it at the time of writing (siphon-sip is on 0.26.3). Features `tokio` and `system-config` only: plain UDP and TCP to the
resolvers in the machine's own configuration, with none of DNSSEC, DNS over TLS or HTTPS, or QUIC.

- **Publisher.** The Hickory DNS project (`hickory-dns/hickory-dns`), MIT OR Apache-2.0. Its resolver,
  `hickory-proto` and `hickory-net` are released together at one version.
- **Unsafe and build scripts.** None in `hickory-resolver`, `hickory-proto` or `hickory-net` on Linux
  (searched in the 0.26.3 sources when the crate was added, not repeated for the 0.26.4 patch; the Android and Apple system-configuration files are the only ones that
  mention it, and they are not compiled here). No `build.rs` in any of the three.
- **New to the tree on Linux: 16 crates.** `hickory-resolver`, `hickory-proto`, `hickory-net`; `moka` with
  `crossbeam-channel`, `crossbeam-epoch`, `crossbeam-utils`, `tagptr`, `equivalent`, `uuid`, `portable-atomic`
  and `critical-section`; and `resolv-conf`, `ipnet`, `prefix-trie` and `either`. The lockfile gains 33
  entries in all; the rest (the Windows, macOS and Android system-configuration crates) are target-gated and
  not compiled for the Linux image.
- **Network.** It talks only to the nameservers in `/etc/resolv.conf`, once per trunk host per sweep, and
  never on a call's path.
- **Not covered.** No independent audit of the crate beyond reading it, and the publisher's owner list
  was not checked against the registry from this checkout.

## The XML reader

`quick-xml` 0.42.0 reads the simservs document an XCAP client writes
(`crates/siphon-pbx-core/src/simservs/xml.rs`). It is the one XML parser in the tree, used through its
namespace-aware reader into a small owned element tree, never through serde. It is the same crate at the
same version siphon-sip, siphon-http and siphon-smpp ship. Default features only: no `serialize`, no
`encoding` (input must already be UTF-8), no async.

- **Publisher.** The `quick-xml` project (`tafia/quick-xml`), MIT. Three owners on crates.io at the time of
  writing: tafia, Mingun and dralley.
- **Unsafe and build scripts.** The crate declares `#![forbid(unsafe_code)]` and has no `build.rs`.
- **New to the tree: one crate.** Its only dependency, `memchr`, is already here. The lockfile gains the
  `quick-xml` entry and one dependency edge from `siphon-pbx-core`.
- **What it is trusted with, and what is not left to it.** The body of a write that arrives over the
  network. Our reader refuses any DOCTYPE before it looks at entities (so there are no external entities
  and nothing to expand), keeps only the five predefined entities and character references, accepts
  UTF-8 only, and caps the body at 64 KiB and the nesting at 32 levels, all checked by tests that include
  a billion-laughs document.
- **Not covered.** No independent audit of the crate beyond reading its reader; the owner list was read
  from the registry once and is not monitored.

The tests validate what the PBX writes with `xmllint` (`libxml2-utils`), which is a developer and CI
tool only and is never shipped.

## The Arnacon signature check

`k256` 0.14.0 and `sha3` 0.12.0 check an Arnacon app's sign-in
(`crates/siphon-pbx-core/src/arnacon_signature.rs`): `k256` recovers the secp256k1 public key that made an EIP-191
`personal_sign` signature, and `sha3`'s Keccak-256 hashes the message, turns the key into an address and computes
the ENS namehash. Approved 2026-12-07. Both without default features: `k256` with `ecdsa` (for recovery) and
`std` only, so no Schnorr, ECDH, PEM, serde or precomputed tables; `sha3` with neither `oid` nor `alloc`. They use
the `digest` 0.11 already in the tree for `sha2` and `hmac`.

- **Publisher.** RustCrypto, MIT OR Apache-2.0. Owners on crates.io when they were added: tarcieri and the
  `rustcrypto/elliptic-curves` team for `k256`, newpavlov and the `rustcrypto/hashes` team for `sha3`.
- **Unsafe and build scripts.** No `build.rs` in any of the new crates. `k256`, `sha3`, `ecdsa`'s signature
  traits, `primefield`, `wnaf`, `sec1`, `spki`, `pkcs8` and `serdect` declare `#![forbid(unsafe_code)]`; the
  `unsafe` that remains is in `crypto-bigint` and `keccak` (constant-time and SIMD paths), `der`, `elliptic-curve`,
  `sponge-cursor`, and the `base16ct` and `base64ct` codecs.
- **New to the tree: 22 crates.** `k256`, `sha3`, `ecdsa`, `elliptic-curve`, `crypto-bigint`, `primefield`,
  `primeorder`, `wnaf`, `ff` and `group` (zkcrypto), `rfc6979`, `signature`, `sec1`, `der`, `spki`, `pkcs8`,
  `serdect`, `base16ct`, `base64ct`, `cpubits`, `keccak` and `sponge-cursor`. Every one is RustCrypto's but `ff`
  and `group`, which are the Zcash developers' (`zkcrypto`). `cargo deny` passes for advisories, bans, licences
  and sources.
- **What it is trusted with.** A signature and a short string from the public app listener, and only after the
  identity they claim is found bound here. Recovery is checked against published vectors (EIP-2098's two, and
  eth-account's `personal_sign` vector), the hash against go-ethereum's empty-input constant and ERC-721's
  interface id, and the namehash against EIP-137's.
- **Not covered.** No independent audit of these releases beyond reading them, and the owner lists were read
  from the registry once and are not monitored.

## HTTP/2 for Apple's push service

hyper's `http2` feature, for the one endpoint the outbound client reaches that speaks nothing but HTTP/2: Apple's
push service, which an Arnacon push plan sends an iPhone's wake to (`crates/siphon-pbx-core/src/https.rs`,
`Request::over_http2`). Approved 2026-12-08. The client only: the server side stays HTTP/1.1. It brings `h2`
0.4.21 and what `h2` needs that was not already here.

- **Publisher.** `h2` is the hyper project's (`hyperium/h2`), MIT, owners carllerche, seanmonstar and olix0r;
  0.4.21 was published by seanmonstar on 2026-11-24. `fnv` 1.0.7 is Servo's (`servo/rust-fnv`), MIT OR
  Apache-2.0, published 2020-05-14. `indexmap` 2.14.2 (`indexmap-rs/indexmap`, Apache-2.0 OR MIT, owners bluss
  and cuviper) and `hashbrown` 0.17.1 (`rust-lang/hashbrown`, the standard library's own hash table, MIT OR
  Apache-2.0, owned by the Rust project) are the versions siphon-sip and siphon-rtp already ship; siphon-http
  ships `h2` 0.4.19.
- **Unsafe and build scripts.** No `build.rs` in any of the four. `fnv` has no `unsafe`. `h2` has one block, a
  UTF-8 view of bytes its constructors have already validated. `indexmap`'s is slice reborrows and disjoint
  mutable access to its entries; `hashbrown` is a raw hash table and is mostly `unsafe`, as the standard library's
  copy of it is.
- **New to the tree: 4 crates.** `h2`, `fnv`, `indexmap` and `hashbrown`, the last with no features and so no
  dependencies. Everything else `h2` needs (`atomic-waker`, `bytes`, `futures-core`, `futures-sink`, `http`,
  `slab`, `tokio`, `tokio-util`, `tracing`) and `indexmap`'s `equivalent` were already here. `cargo deny` passes
  for bans, licences and sources.
- **What it is trusted with.** One request per connection to a host a push plan names, screened against the
  public internet like every other push step, within the step's 10 seconds and the 256 KiB answer ceiling.
  HTTP/2 is offered by ALPN over TLS only and a server that does not agree to it is refused, never spoken to in
  HTTP/1.1 instead. Tested against hyper's own HTTP/2 server on loopback.
- **Not covered.** No independent audit beyond reading the `unsafe`, and the owner lists were read from the
  registry once and are not monitored.

## The registrar store

The telephony stack runs **`valkey/valkey`**, which siphon-sip keeps its registrar in so a restarted siphon-sip
still holds every phone. Pinned by the digest of the multi-architecture index, `sha256:19f0b3d3...e5` (full
value in `deploy/docker-compose.telephony.yml`), at release 8.0.12 on Alpine 3.24: the same pin the
two-node end-to-end job has run since the registrar moved onto it.

- **Publisher.** The Valkey project, under the Linux Foundation, BSD-3-Clause, from its own `valkey/valkey`
  repository on Docker Hub.
- **Size and contents.** About 41 MB unpacked for linux/amd64: the server and its CLI on Alpine. Run as the
  image's own `valkey` user (uid 999), not root.
- **Network.** It listens on the stack's internal address only, published nowhere, and requires a password
  `init` generates. It fetches nothing when it runs.
- **What it holds.** Each phone's binding (its contact address and expiry), under the node's own key prefix.
  No credential: digest checks read Postgres.
- **Not covered.** No signature or provenance check beyond the digest pin, and no scan of its layers.

## Images the end-to-end suite runs

Beyond the images the stack ships, `deploy/e2e` starts one more, in the end-to-end suite alone: it is in
`deploy/e2e/docker-compose.srv-dns.yml` and in no file under `deploy/`, so no deployment can run it.

- **`coredns/coredns`**, the authoritative DNS server for the SRV-only carrier step (a name that has
  SRV records and no address record, which a stack cannot be shown to resolve without a real DNS server
  answering for it). Pinned by the digest of the multi-architecture index, `sha256:0a9d8c8d...a26` (full
  value in the compose file), at release 1.15.0.
  - **Publisher.** The CoreDNS project, a graduated project of the CNCF, from its own `coredns/coredns`
    repository on Docker Hub.
  - **Size and contents.** About 80 MB unpacked for linux/amd64: one statically linked binary, no shell
    and no package manager, run as a non-root user (65532).
  - **Network.** It fetches nothing when it runs. Its Corefile (`deploy/e2e/srv-dns/Corefile`) serves one
    static zone from a file beside it and forwards every other query to the resolver the container was
    given, so the rest of the run resolves as it did without it.
  - **Not covered.** No signature or provenance check of the image beyond the digest pin, and no scan of
    its layers. It is a test fixture on a test network that holds no secret and sees no real traffic.

## Fonts and other bundled assets

The UI bundles its typefaces (Inter and JetBrains Mono, both SIL Open Font License 1.1) rather than
fetching them at runtime, because a PBX has to work on a closed network. The files, their versions,
their checksums and their licences are in `web/public/fonts`, and they are the released files
unmodified.

## Known gaps

Stated honestly, because a supply-chain page that overclaims is worse than none:

- **No container image bill of materials or build provenance.** The documents describe the crate and
  web graphs, not the image layers under them. Scan the image with your registry scanner until
  `docker buildx --sbom --provenance` is wired.
- **No signing of artifacts.**
- **The web graph is enumerated but not scanned in CI.** `cargo deny` covers the Rust side; the
  CycloneDX document for the web side is produced for your scanner rather than checked here.
