#!/usr/bin/env bash
#
# Build siphon-pbx here, deploy it to a remote host.
#
# The image is built on this machine and shipped as a tarball, because a Rust release build wants
# more CPU and memory than a small VPS has. Nothing is built on the far end.
#
#   ./deploy-remote.sh <ssh-target> [git-ref]
#
#   ./deploy-remote.sh pbx.example.com          # deploys origin/main
#   ./deploy-remote.sh root@198.51.100.7 v1.2.3 # deploys a tag
#
# Run it from a clone of siphon-pbx. It deploys the committed ref, never your working tree, so an
# uncommitted experiment cannot reach a server by accident.
#
# FIRST RUN on a new host, once, by hand:
#
#   ssh <target> 'sudo mkdir -p /opt/siphon-pbx/deploy'
#   ssh <target> 'sudo install -m 600 /dev/null /opt/siphon-pbx/deploy/.env'
#   ssh <target> 'sudo nano /opt/siphon-pbx/deploy/.env'
#
# with at least:
#
#   COMPOSE_FILE=docker-compose.yml:docker-compose.telephony.yml:docker-compose.tls.yml
#   SIPHON_PBX_PUBLIC_URL=https://pbx-admin.example.com
#   SIPHON_PBX_SIP_ADDRESS=198.51.100.7          # the host's PUBLIC address, advertised in SDP
#
# The .env holds secrets, lives only on the server, and is never in the repo or in this archive.
# This script does not touch it.
#
# The host needs docker and the compose plugin, ports 80 and 443 open to the world for
# certificates, 5061 for TLS phones, and whatever UDP media window you configure.

set -euo pipefail

TARGET="${1:-}"
REF="${2:-origin/main}"
REMOTE_DIR="${REMOTE_DIR:-/opt/siphon-pbx}"

if [ -z "$TARGET" ]; then
    # Everything above `set -euo pipefail` is the usage text, so it cannot drift out of date.
    sed -n '2,/^$/p' "$0" | sed -n '/^#/p' | sed 's/^# \{0,1\}//'
    exit 2
fi

say() { printf '\n== %s\n' "$*"; }
die() { printf '\nFAILED: %s\n' "$*" >&2; exit 1; }

command -v docker >/dev/null || die "docker is not on this machine"
git rev-parse --git-dir >/dev/null 2>&1 || die "run this from a clone of siphon-pbx"

say "resolving $REF"
git fetch --quiet origin || true
SHA=$(git rev-parse --verify "${REF}^{commit}") || die "no such ref: $REF"
SHORT=${SHA:0:7}
echo "deploying $SHORT"

# ---------------------------------------------------------------------------
# The far end has to be able to run what we build. The media engine's published
# images have been amd64-only, so an arm64 VPS cannot run this stack at all and
# it is much kinder to say so now than to fail three minutes in.
# ---------------------------------------------------------------------------
say "checking the host"
REMOTE_ARCH=$(ssh "$TARGET" 'uname -m') || die "cannot ssh to $TARGET"
LOCAL_ARCH=$(uname -m)
[ "$REMOTE_ARCH" = "x86_64" ] || die "host is $REMOTE_ARCH; the media engine ships amd64 images only"
[ "$LOCAL_ARCH" = "$REMOTE_ARCH" ] || die "this machine is $LOCAL_ARCH and the host is $REMOTE_ARCH; build with buildx --platform linux/amd64 instead"
ssh "$TARGET" 'command -v docker >/dev/null' || die "docker is not on the host"
ssh "$TARGET" "sudo test -f $REMOTE_DIR/deploy/.env" || die "$REMOTE_DIR/deploy/.env is missing; see the header of this script"

WORK=$(mktemp -d)
CHECKOUT="$WORK/src"
# The checkout is a git worktree, so removing the directory is not enough: git keeps its own record
# of it and a later `git worktree add` complains about a path it still believes in. Prune on the way
# out, including when the build fails, which is exactly when it would otherwise be left behind.
cleanup() {
    git worktree remove --force "$CHECKOUT" 2>/dev/null || true
    git worktree prune 2>/dev/null || true
    rm -rf "$WORK"
}
trap cleanup EXIT

# ---------------------------------------------------------------------------
# Build from a clean checkout of the commit, not from the working tree, so what
# ships is exactly what is committed.
# ---------------------------------------------------------------------------
say "building siphon-pbx:$SHORT from a clean checkout"
git worktree add --detach --quiet "$CHECKOUT" "$SHA"
docker build --tag "siphon-pbx:$SHORT" "$CHECKOUT"

docker save --output "$WORK/image.tar" "siphon-pbx:$SHORT"
git archive --format=tar --output "$WORK/deploy.tar" "$SHA" deploy Dockerfile .dockerignore

# The image id is recomputed when docker loads a tarball, so it will NOT match.
# The filesystem layers do match, and they are what actually ships.
LAYERS=$(docker image inspect "siphon-pbx:$SHORT" --format '{{range .RootFS.Layers}}{{println .}}{{end}}')

say "copying to $TARGET ($(du -h "$WORK/image.tar" | cut -f1))"
scp -q "$WORK/image.tar" "$TARGET:/tmp/siphon-pbx-$SHORT.tar"
scp -q "$WORK/deploy.tar" "$TARGET:/tmp/deploy-$SHORT.tar"

# ---------------------------------------------------------------------------
# Back up before anything changes. A release may carry a database migration and
# some of those cannot be undone by putting the old image back.
# ---------------------------------------------------------------------------
say "backing up"
ssh "$TARGET" "cd $REMOTE_DIR/deploy && sudo docker compose exec -T postgres pg_dump -U siphon_pbx -Fc siphon_pbx > /tmp/backup-$SHORT.dump" \
    || echo "no database yet; skipping the dump (first deploy?)"
if ssh "$TARGET" "test -s /tmp/backup-$SHORT.dump"; then
    ssh "$TARGET" "sudo mv /tmp/backup-$SHORT.dump $REMOTE_DIR/backup-before-$SHORT.dump && sudo chown root:root $REMOTE_DIR/backup-before-$SHORT.dump && sudo chmod 600 $REMOTE_DIR/backup-before-$SHORT.dump"
    # pg_restore is usually not installed on the host, so read the dump with the postgres image.
    ENTRIES=$(ssh "$TARGET" "sudo docker run --rm -v $REMOTE_DIR/backup-before-$SHORT.dump:/b.dump:ro postgres:17-alpine pg_restore --list /b.dump 2>/dev/null | grep -c '^[0-9]'")
    echo "dump verified, $ENTRIES entries: $REMOTE_DIR/backup-before-$SHORT.dump"
fi
ssh "$TARGET" "cd $REMOTE_DIR && sudo tar czf deploy-before-$SHORT.tgz deploy && sudo chmod 600 deploy-before-$SHORT.tgz" || true

say "loading the image"
ssh "$TARGET" "sudo docker load --input /tmp/siphon-pbx-$SHORT.tar"

REMOTE_LAYERS=$(ssh "$TARGET" "sudo docker image inspect siphon-pbx:$SHORT --format '{{range .RootFS.Layers}}{{println .}}{{end}}'")
[ "$LAYERS" = "$REMOTE_LAYERS" ] || die "the loaded image does not match what was built here"
echo "layers match the local build"

# Keep the previous image tagged so a rollback is one retag away.
PREVIOUS=$(ssh "$TARGET" "sudo docker image inspect siphon-pbx:local --format '{{.Id}}' 2>/dev/null" || true)
if [ -n "$PREVIOUS" ]; then
    echo "previous image stays available for rollback"
fi

say "installing the deploy files"
# The archive holds deploy/, Dockerfile and .dockerignore. It does NOT hold .env, so the
# server's own settings and secrets survive.
ssh "$TARGET" "sudo tar -xf /tmp/deploy-$SHORT.tar -C $REMOTE_DIR"
ssh "$TARGET" "sudo docker tag siphon-pbx:$SHORT siphon-pbx:local"

# ---------------------------------------------------------------------------
# Starting. Note this restarts the SIP service even when only the application
# changed, because the config is re-rendered on every start and the SIP service
# depends on that. Phones re-register within a minute; calls in progress drop.
# ---------------------------------------------------------------------------
say "starting"
ssh "$TARGET" "cd $REMOTE_DIR/deploy && sudo docker compose up -d --no-build"

say "waiting for telephony to come up"
ssh "$TARGET" "cd $REMOTE_DIR/deploy && sudo docker compose run --rm telephony-ready" || die "telephony did not come up; try: ssh $TARGET 'cd $REMOTE_DIR/deploy && sudo docker compose logs --tail 80 siphon-pbx siphon-sip'"

say "checking"
ssh "$TARGET" "cd $REMOTE_DIR/deploy && sudo docker compose logs siphon-pbx --since 5m 2>&1 | grep -E 'database schema is current|applied database migration' | tail -5" || true
ssh "$TARGET" "cd $REMOTE_DIR/deploy && sudo docker compose logs siphon-pbx --since 5m 2>&1 | grep -c 'connected to siphon-sip' >/dev/null && echo 'control plane connected'" || echo "WARNING: no control-plane connection logged"

PUBLIC_URL=$(ssh "$TARGET" "sudo grep -oP '(?<=^SIPHON_PBX_PUBLIC_URL=).*' $REMOTE_DIR/deploy/.env" || true)
if [ -n "$PUBLIC_URL" ]; then
    CODE=$(curl -s -o /dev/null -w '%{http_code}' --max-time 20 "$PUBLIC_URL/" || echo 000)
    VERIFY=$(curl -s -o /dev/null -w '%{ssl_verify_result}' --max-time 20 "$PUBLIC_URL/" || echo 1)
    echo "$PUBLIC_URL answered $CODE (certificate verify result $VERIFY)"
    [ "$CODE" = "200" ] || echo "WARNING: expected 200. A brand new name can take a minute to get its certificate."
fi

say "cleaning up"
ssh "$TARGET" "rm -f /tmp/siphon-pbx-$SHORT.tar /tmp/deploy-$SHORT.tar"

cat <<EOF

Deployed $SHORT to $TARGET.

  rollback     ssh $TARGET 'sudo docker tag siphon-pbx:<previous-sha> siphon-pbx:local'
               ssh $TARGET 'cd $REMOTE_DIR/deploy && sudo docker compose up -d --no-build'
  database     $REMOTE_DIR/backup-before-$SHORT.dump
  settings     $REMOTE_DIR/deploy-before-$SHORT.tgz
  logs         ssh $TARGET 'cd $REMOTE_DIR/deploy && sudo docker compose logs -f siphon-pbx'

A release that applied a migration may not be reversible by retagging the old image alone. If the
log above shows migrations were applied, restore the dump as well when rolling back.
EOF
