# Supply chain

Two questions get asked about anything that runs in a phone system: what is inside it, and how do
you know it is not vulnerable. This page answers both for siphon-pbx, and says plainly what is not
covered yet.

## Bill of materials

Every CI run produces a bill of materials from the exact dependency graphs that build the artifact,
uploaded as the `sbom` artifact of the run:

| Document | Format | Covers |
|---|---|---|
| `siphon-pbx.spdx.json` | SPDX 2.3 (JSON) | the Rust crate graph, from `Cargo.lock` |
| `siphon-pbx.cdx.json` | CycloneDX 1.4 (JSON) | the same graph, for vulnerability scanners |
| `siphon-pbx-web.cdx.json` | CycloneDX (JSON) | the web packages, runtime only, from `web/package-lock.json` |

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
npm ci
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

## The DNS resolver

`hickory-resolver` 0.26.3 asks for the SRV records of a carrier that publishes no address record, which
`tokio::net::lookup_host` cannot (`crates/siphon-pbx-core/src/trunk_hosts.rs`). It is the same crate at the
same version siphon-sip ships. Features `tokio` and `system-config` only: plain UDP and TCP to the
resolvers in the machine's own configuration, with none of DNSSEC, DNS over TLS or HTTPS, or QUIC.

- **Publisher.** The Hickory DNS project (`hickory-dns/hickory-dns`), MIT OR Apache-2.0. Its resolver,
  `hickory-proto` and `hickory-net` are released together at one version.
- **Unsafe and build scripts.** None in `hickory-resolver`, `hickory-proto` or `hickory-net` on Linux
  (searched in the 0.26.3 sources; the Android and Apple system-configuration files are the only ones that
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

- **No release workflow yet**, so the documents live as CI artifacts rather than release assets. When
  releases start, they attach there as they do for siphon-sip and siphon-rtp.
- **No container image bill of materials or build provenance.** The documents describe the crate and
  web graphs, not the image layers under them. Scan the image with your registry scanner until
  `docker buildx --sbom --provenance` is wired.
- **No signing of artifacts.**
- **The web graph is enumerated but not scanned in CI.** `cargo deny` covers the Rust side; the
  CycloneDX document for the web side is produced for your scanner rather than checked here.
