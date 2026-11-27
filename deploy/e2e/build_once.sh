# Sourced by the e2e scripts. build_each_image_once <compose-function> builds every image of the stack
# through exactly one service.
#
# Several services name siphon-pbx's image (init, init-database, the *-apply jobs, siphon-pbx itself),
# each with its own build section. `compose build` and `up --build` then build that one tag once per
# service, in parallel: Docker 29.1 as packaged by Ubuntu fails the second export of the same tag with
# `image "siphon-pbx:<tag>": already exists`, and where the build succeeds the containers can record an
# earlier build than the one the tag ends up on. One service per image avoids both; the rest are started
# with --no-build from what was built.
#
# Every end-to-end run uses the image it builds, never a published one: the compose files default to
# the release image on ghcr.io, image_override.py replaces it with the run's own tag, and SIPHON_PBX_IMAGE
# is unset here so a value left in the caller's environment cannot point a service at another image.
unset SIPHON_PBX_IMAGE

build_each_image_once() {
  local compose_function="$1"
  local configuration services prebuilt="${SIPHON_PBX_E2E_PREBUILT_IMAGE:-}"
  configuration="$("$compose_function" config --format json)" || return 1
  services="$(jq -r '[.services | to_entries[] | select(.value.build != null)
      | {image: (.value.image // .key), name: .key}] | unique_by(.image) | .[]
      | [.name, .image] | @tsv' <<<"$configuration")" ||
    return 1
  [ -n "$services" ] || return 0
  local name image build_services=()
  while IFS=$'\t' read -r name image; do
    # With SIPHON_PBX_E2E_PREBUILT_IMAGE set, siphon-pbx's own image is not built here but tagged from the
    # one an earlier job built from this commit and handed over (docker save / docker load), so a run's
    # jobs share one build instead of each doing it from cold. Its absence is an error, not a reason to
    # build: a job that was meant to use the shared image must not quietly test another one.
    if [ -n "$prebuilt" ] && [ "${image%%:*}" = "siphon-pbx" ]; then
      docker image inspect "$prebuilt" >/dev/null 2>&1 || {
        echo "build_once: SIPHON_PBX_E2E_PREBUILT_IMAGE=$prebuilt is not loaded" >&2
        return 1
      }
      docker tag "$prebuilt" "$image" || return 1
    else
      build_services+=("$name")
    fi
  done <<<"$services"
  [ "${#build_services[@]}" -gt 0 ] || return 0
  "$compose_function" build "${build_services[@]}"
}
