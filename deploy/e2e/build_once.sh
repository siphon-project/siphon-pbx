# Sourced by the e2e scripts. build_each_image_once <compose-function> builds every image of the stack
# through exactly one service.
#
# Several services name siphon-pbx's image (init, init-database, the *-apply jobs, siphon-pbx itself),
# each with its own build section. `compose build` and `up --build` then build that one tag once per
# service, in parallel: Docker 29.1 as packaged by Ubuntu fails the second export of the same tag with
# `image "siphon-pbx:<tag>": already exists`, and where the build succeeds the containers can record an
# earlier build than the one the tag ends up on. One service per image avoids both; the rest are started
# with --no-build from what was built.
build_each_image_once() {
  local compose_function="$1"
  local configuration services
  configuration="$("$compose_function" config --format json)" || return 1
  services="$(jq -r '[.services | to_entries[] | select(.value.build != null)
      | {image: (.value.image // .key), name: .key}] | unique_by(.image) | .[].name' <<<"$configuration")" ||
    return 1
  [ -n "$services" ] || return 0
  # shellcheck disable=SC2086 # one word per service name
  "$compose_function" build $services
}
