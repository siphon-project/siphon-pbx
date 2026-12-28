# The fax rasteriser: siphon-pbx's own binary run as `fax-rasteriser serve`, beside poppler, drawing
# uploaded PDFs into fax pages.
#
# Drawing a PDF parses a document someone uploaded, so it happens here and not in siphon-pbx. The binary
# is copied out of the siphon-pbx image named by SIPHON_PBX_IMAGE (no default: name the one you ship),
# so the sidecar runs exactly the build that ships rather than a second build of it. The base is pinned
# by digest, as the voice runtime's is, so a rebuild is the same image.
#
# Run it with nothing to reach and nothing to keep. The socket is the only way in:
#
#   network_mode: none
#   read_only: true
#   tmpfs: ["/tmp:size=512m,mode=1777"]     # each document's work directory
#   cap_drop: [ALL]
#   security_opt: ["no-new-privileges:true"]
#   pids_limit: 64
#   mem_limit: 1g
#   volumes: ["fax-rasteriser:/run/fax-rasteriser"]   # shared with siphon-pbx, which connects to
#                                                     # /run/fax-rasteriser/socket
#
# Both run as uid 10001, so the socket needs no wider permissions than its owner's.

ARG SIPHON_PBX_IMAGE
FROM ${SIPHON_PBX_IMAGE} AS siphon-pbx

FROM debian:bookworm-slim@sha256:8fc23199a66929a35c183c2592c022cd5a99f07fd512fc0e1b9cee4b7329fe2c

# poppler-utils: pdfinfo and pdftoppm. Most PDFs do not embed the PostScript standard fonts (Helvetica,
# Times, Courier); fonts-urw-base35 has metric-compatible ones, and DejaVu covers other Latin text, so a
# document's text is drawn rather than silently missing. The font cache is built here because the
# running filesystem is read-only.
RUN apt-get update \
    && apt-get install --no-install-recommends --yes \
        poppler-utils fontconfig fonts-urw-base35 fonts-dejavu-core \
    && rm -rf /var/lib/apt/lists/* \
    && fc-cache --force \
    && useradd --system --uid 10001 --no-create-home --home-dir /nonexistent --shell /usr/sbin/nologin siphon-pbx \
    && mkdir /run/fax-rasteriser \
    && chown siphon-pbx /run/fax-rasteriser

COPY --from=siphon-pbx /usr/local/bin/siphon-pbx /usr/local/bin/siphon-pbx

USER siphon-pbx
ENTRYPOINT ["siphon-pbx", "fax-rasteriser", "serve", "--socket", "/run/fax-rasteriser/socket"]
