# siphon-pbx in one image: the web UI is built first and embedded in the binary, so the running
# container serves the API and the UI from a single process with no assets on disk.

FROM node:22-bookworm-slim AS web
WORKDIR /web
COPY web/package.json web/package-lock.json ./
# No install script of any package runs (docs/supply-chain.md).
RUN npm ci --ignore-scripts --no-audit --no-fund
COPY web/ ./
RUN npm run build

FROM rust:1.100.0-bookworm AS build
WORKDIR /src
# Fetch dependencies against the lockfile first, so a source-only change reuses this layer.
COPY Cargo.toml Cargo.lock rust-toolchain.toml clippy.toml ./
COPY crates/siphon-pbx/Cargo.toml crates/siphon-pbx/
COPY crates/siphon-pbx-api/Cargo.toml crates/siphon-pbx-api/
COPY crates/siphon-pbx-control/Cargo.toml crates/siphon-pbx-control/
COPY crates/siphon-pbx-core/Cargo.toml crates/siphon-pbx-core/
COPY crates/siphon-pbx-flow/Cargo.toml crates/siphon-pbx-flow/
RUN mkdir -p crates/siphon-pbx/src crates/siphon-pbx-api/src crates/siphon-pbx-control/src crates/siphon-pbx-core/src crates/siphon-pbx-flow/src \
    && echo 'fn main() {}' > crates/siphon-pbx/src/main.rs \
    && touch crates/siphon-pbx-api/src/lib.rs crates/siphon-pbx-control/src/lib.rs crates/siphon-pbx-core/src/lib.rs crates/siphon-pbx-flow/src/lib.rs \
    && cargo fetch --locked
COPY crates/ crates/
COPY --from=web /web/dist web/dist
RUN touch crates/*/src/lib.rs crates/siphon-pbx/src/main.rs \
    && cargo build --release --locked --bin siphon-pbx \
    && strip target/release/siphon-pbx

FROM debian:bookworm-slim AS runtime
# openssl: the telephony stack's init-sip-tls one-shot runs this image to generate the self-signed
# certificate for the internal Caddy->siphon-sip TLS hop (deploy/docker-compose.telephony.yml).
RUN apt-get update \
    && apt-get install --no-install-recommends --yes ca-certificates openssl \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --system --uid 10001 --home /var/lib/siphon-pbx --create-home siphon-pbx
COPY --from=build /src/target/release/siphon-pbx /usr/local/bin/siphon-pbx
USER siphon-pbx
WORKDIR /var/lib/siphon-pbx
ENV SIPHON_PBX_LISTEN=0.0.0.0:8080
EXPOSE 8080
ENTRYPOINT ["siphon-pbx"]
