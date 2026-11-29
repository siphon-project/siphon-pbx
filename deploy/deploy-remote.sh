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
# To run voice bots on the host itself, name the voice layer in the server's COMPOSE_FILE, after the
# telephony layer:
#
#   COMPOSE_FILE=docker-compose.yml:docker-compose.telephony.yml:docker-compose.voice.yml:docker-compose.tls.yml
#
# On the host-namespace shape (docker-compose.host.yml) name docker-compose.voice-host.yml as well,
# after both; the script refuses to deploy a COMPOSE_FILE that names the two without it.
#
# This script reads that line. When the voice layer is named it builds the voice runtime image here
# too and ships it with the rest; when it is not, nothing about the runtime is built or copied.
# SIPHON_PBX_VOICE_LOCAL_MODELS=1 in the same file builds it with the models that run in its own
# process, which is gigabytes larger.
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

# The compose files default to the published image. This script ships the image it built here, tagged
# siphon-pbx:local on the server, so every compose call on the far end names that one explicitly.
COMPOSE_REMOTE="sudo env SIPHON_PBX_IMAGE=siphon-pbx:local docker compose"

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

# ---------------------------------------------------------------------------
# The voice runtime is a second image, and the stack is started with --no-build,
# so a host whose COMPOSE_FILE names the voice layer runs whatever runtime image
# was last loaded onto it. Unless it is shipped here, a change to the runtime
# never arrives and a host enabling the layer for the first time has no image to
# start at all. The server's own settings decide, since they are what compose
# will read.
# ---------------------------------------------------------------------------
REMOTE_COMPOSE_FILE=$(ssh "$TARGET" "sudo grep -oP '(?<=^COMPOSE_FILE=).*' $REMOTE_DIR/deploy/.env" || true)
VOICE=no
case ":$REMOTE_COMPOSE_FILE:" in
    *:docker-compose.voice.yml:*) VOICE=yes ;;
esac
# The host-namespace shape keeps the runtime's own override in a layer of its own, which has to be named
# after both. Without it compose still starts the stack, with the runtime alone in a namespace the engine
# cannot dial, so every call to a bot this host runs would fail and nothing would say why. Said here.
# Its position matters as much as its presence: `network_mode` is a scalar and the last layer naming it
# wins, so it must come after the voice layer and the host layer both.
HOST_LAYER_AT=0
VOICE_LAYER_AT=0
VOICE_HOST_LAYER_AT=0
POSITION=0
IFS=: read -r -a REMOTE_LAYERS <<<"$REMOTE_COMPOSE_FILE"
for LAYER in "${REMOTE_LAYERS[@]}"; do
    POSITION=$((POSITION + 1))
    case "$LAYER" in
        docker-compose.host.yml) HOST_LAYER_AT=$POSITION ;;
        docker-compose.voice.yml) VOICE_LAYER_AT=$POSITION ;;
        docker-compose.voice-host.yml) VOICE_HOST_LAYER_AT=$POSITION ;;
    esac
done
if [ "$VOICE_LAYER_AT" -gt 0 ] && [ "$HOST_LAYER_AT" -gt 0 ]; then
    if [ "$VOICE_HOST_LAYER_AT" -le "$VOICE_LAYER_AT" ] || [ "$VOICE_HOST_LAYER_AT" -le "$HOST_LAYER_AT" ]; then
        die "COMPOSE_FILE names docker-compose.voice.yml and docker-compose.host.yml, so it must also name docker-compose.voice-host.yml after both; without it the voice runtime cannot be reached by the media engine"
    fi
fi
VOICE_LOCAL_MODELS=$(ssh "$TARGET" "sudo grep -oP '(?<=^SIPHON_PBX_VOICE_LOCAL_MODELS=).*' $REMOTE_DIR/deploy/.env" || true)
VOICE_LOCAL_MODELS=${VOICE_LOCAL_MODELS:-0}
if [ "$VOICE" = yes ]; then
    echo "the host runs the voice layer (local models: $VOICE_LOCAL_MODELS); its runtime image ships too"
else
    echo "the host does not name the voice layer; the voice runtime is not built or shipped"
fi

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
# The voice runtime, from the same clean checkout. It changes far less often
# than the application and is the larger image, so it is copied only when the
# host does not already hold these exact layers. A rebuild of unchanged inputs
# comes out of the build cache with the same layers; a machine with no cache
# builds new ones and ships them, which costs a copy and is never wrong.
# ---------------------------------------------------------------------------
SHIP_VOICE=no
KEPT_VOICE=no
if [ "$VOICE" = yes ]; then
    say "building siphon-pbx-voice-runtime:$SHORT from the same checkout"
    docker build --build-arg "WITH_LOCAL_MODELS=$VOICE_LOCAL_MODELS" --tag "siphon-pbx-voice-runtime:$SHORT" "$CHECKOUT/deploy/voice-runtime"
    VOICE_LAYERS=$(docker image inspect "siphon-pbx-voice-runtime:$SHORT" --format '{{range .RootFS.Layers}}{{println .}}{{end}}')
    HELD_VOICE_LAYERS=$(ssh "$TARGET" "sudo docker image inspect siphon-pbx-voice-runtime:local --format '{{range .RootFS.Layers}}{{println .}}{{end}}' 2>/dev/null" || true)
    if [ "$VOICE_LAYERS" = "$HELD_VOICE_LAYERS" ]; then
        echo "the host already holds this voice runtime; not copying it again"
    else
        SHIP_VOICE=yes
        docker save --output "$WORK/voice.tar" "siphon-pbx-voice-runtime:$SHORT"
        say "copying the voice runtime to $TARGET ($(du -h "$WORK/voice.tar" | cut -f1))"
        scp -q "$WORK/voice.tar" "$TARGET:/tmp/siphon-pbx-voice-runtime-$SHORT.tar"
    fi
fi

# ---------------------------------------------------------------------------
# Back up before anything changes. A release may carry a database migration and
# some of those cannot be undone by putting the old image back.
# ---------------------------------------------------------------------------
say "backing up"
ssh "$TARGET" "cd $REMOTE_DIR/deploy && $COMPOSE_REMOTE exec -T postgres pg_dump -U siphon_pbx -Fc siphon_pbx > /tmp/backup-$SHORT.dump" \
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

if [ "$SHIP_VOICE" = yes ]; then
    say "loading the voice runtime"
    ssh "$TARGET" "sudo docker load --input /tmp/siphon-pbx-voice-runtime-$SHORT.tar"
    LOADED_VOICE_LAYERS=$(ssh "$TARGET" "sudo docker image inspect siphon-pbx-voice-runtime:$SHORT --format '{{range .RootFS.Layers}}{{println .}}{{end}}'")
    [ "$VOICE_LAYERS" = "$LOADED_VOICE_LAYERS" ] || die "the loaded voice runtime does not match what was built here"
    echo "layers match the local build"
    # Kept under a name of its own before :local moves, so a rollback of the runtime is one retag
    # away as the application's is. Nothing to keep on a host enabling the layer for the first time.
    if ssh "$TARGET" "sudo docker tag siphon-pbx-voice-runtime:local siphon-pbx-voice-runtime:before-$SHORT 2>/dev/null"; then
        KEPT_VOICE=yes
    fi
    ssh "$TARGET" "sudo docker tag siphon-pbx-voice-runtime:$SHORT siphon-pbx-voice-runtime:local"
fi

# ---------------------------------------------------------------------------
# Starting. The SIP service's config is re-rendered on every start. When that
# changed it, apply-telephony asks the SIP service to reload it, and restarts the
# service only when the change is one it applies on a restart (its last line says
# which, and names the fields). A restart drops its registrations until phones
# refresh, and calls in progress. A file the SIP service refuses as invalid fails
# apply-telephony, and the readiness wait below with it, with the service left
# running on what it read before. The TLS proxy needs no step of its own: when
# init-proxy is recreated by the new release it loads its render into the running
# Caddy, and a render Caddy refuses fails the `up` below.
# ---------------------------------------------------------------------------
say "starting"
ssh "$TARGET" "cd $REMOTE_DIR/deploy && $COMPOSE_REMOTE up -d --no-build"
ssh "$TARGET" "cd $REMOTE_DIR/deploy && $COMPOSE_REMOTE logs --no-log-prefix apply-telephony 2>&1 | tail -n 1" || true

say "waiting for telephony to come up"
# --no-deps: `up` above already started everything the probe needs. Without it, `compose run` brings the
# dependencies up again under a configuration hash of its own and recreates siphon-sip, which drops every
# phone's registration a second time on each deploy.
ssh "$TARGET" "cd $REMOTE_DIR/deploy && $COMPOSE_REMOTE run --rm --no-deps telephony-ready" || die "telephony did not come up; try: ssh $TARGET 'cd $REMOTE_DIR/deploy && $COMPOSE_REMOTE logs --tail 80 siphon-pbx siphon-sip'"

say "checking"
ssh "$TARGET" "cd $REMOTE_DIR/deploy && $COMPOSE_REMOTE logs siphon-pbx --since 5m 2>&1 | grep -E 'database schema is current|applied database migration' | tail -5" || true
ssh "$TARGET" "cd $REMOTE_DIR/deploy && $COMPOSE_REMOTE logs siphon-pbx --since 5m 2>&1 | grep -c 'connected to siphon-sip' >/dev/null && echo 'control plane connected'" || echo "WARNING: no control-plane connection logged"

PUBLIC_URL=$(ssh "$TARGET" "sudo grep -oP '(?<=^SIPHON_PBX_PUBLIC_URL=).*' $REMOTE_DIR/deploy/.env" || true)
if [ -n "$PUBLIC_URL" ]; then
    CODE=$(curl -s -o /dev/null -w '%{http_code}' --max-time 20 "$PUBLIC_URL/" || echo 000)
    VERIFY=$(curl -s -o /dev/null -w '%{ssl_verify_result}' --max-time 20 "$PUBLIC_URL/" || echo 1)
    echo "$PUBLIC_URL answered $CODE (certificate verify result $VERIFY)"
    [ "$CODE" = "200" ] || echo "WARNING: expected 200. A brand new name can take a minute to get its certificate."
fi

say "cleaning up"
ssh "$TARGET" "rm -f /tmp/siphon-pbx-$SHORT.tar /tmp/deploy-$SHORT.tar /tmp/siphon-pbx-voice-runtime-$SHORT.tar"

if [ "$SHIP_VOICE" = yes ] && [ "$KEPT_VOICE" = yes ]; then
    cat <<EOF

A new voice runtime went out with this deploy. To put the previous one back:

  ssh $TARGET 'sudo docker tag siphon-pbx-voice-runtime:before-$SHORT siphon-pbx-voice-runtime:local'
  ssh $TARGET 'cd $REMOTE_DIR/deploy && $COMPOSE_REMOTE up -d --no-build'
EOF
fi

cat <<EOF

Deployed $SHORT to $TARGET.

  rollback     ssh $TARGET 'sudo docker tag siphon-pbx:<previous-sha> siphon-pbx:local'
               ssh $TARGET 'cd $REMOTE_DIR/deploy && $COMPOSE_REMOTE up -d --no-build'
  database     $REMOTE_DIR/backup-before-$SHORT.dump
  settings     $REMOTE_DIR/deploy-before-$SHORT.tgz
  logs         ssh $TARGET 'cd $REMOTE_DIR/deploy && $COMPOSE_REMOTE logs -f siphon-pbx'

A release that applied a migration may not be reversible by retagging the old image alone. If the
log above shows migrations were applied, restore the dump as well when rolling back.
EOF
