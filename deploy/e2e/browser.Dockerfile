# The browser the end-to-end test drives (deploy/e2e/browser.sh): Debian's Chromium, tshark as the independent
# decoder of what the browser's leg puts on the wire, and Python for the collector and the fake desk phone.
# A test image only: it is built by the script, never published, and nothing in the product runs it.
#
# Built from the repository root (`docker build -f deploy/e2e/browser.Dockerfile .`): the first stage builds
# the browser phone page from the console's pinned JsSIP, the same way the console is built, with the
# install scripts of every package switched off.

FROM node:22-bookworm-slim AS page
WORKDIR /web
COPY web/package.json web/package-lock.json ./
RUN npm ci --ignore-scripts --no-audit --no-fund
COPY web/ ./
RUN npx vite build --config vite.browser-phone.config.ts

FROM debian:bookworm-slim
# wireshark-common asks whether non-root users may capture; the answer is no, because this runs as root with
# the capture capabilities the script grants it, and an unanswered question stops the install.
RUN echo "wireshark-common wireshark-common/install-setuid boolean false" | debconf-set-selections \
    && apt-get update \
    && DEBIAN_FRONTEND=noninteractive apt-get install --no-install-recommends --yes \
        chromium tshark python3 ca-certificates \
    && rm -rf /var/lib/apt/lists/*
COPY --from=page /web/dist-browser-phone /srv/browser-phone
