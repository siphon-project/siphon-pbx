#!/bin/sh
# internal-certificate.sh <directory>: the self-signed certificate for the proxy's re-encrypted hop to
# siphon-sip's internal TLS listener, as tls.crt and tls.key in <directory>. Run by the init-sip-tls
# one-shot (docker-compose.telephony.yml) on every `up`.
#
# The certificate never faces a phone (the proxy terminates the phone's own TLS and skips verifying this
# one), but siphon-sip checks it at start anyway: for every TLS listener that advertises an IP literal, it
# warns when tls.certificate carries no iPAddress subjectAltName for that address. The internal listener
# renders no `advertise` of its own, so what it advertises is SIPHON_PBX_SIP_ADDRESS, or, when that address
# is of the other family, the address the listener binds if it binds a concrete one (the host-namespace
# shape's SIPHON_PBX_SIP_TLS_LISTEN). The certificate carries both, so the warning does not fire and an
# operator is not sent looking for a setting that is not missing.
#
# Kept when it already covers every one of those addresses and has its key, so an unchanged address leaves
# the pair alone. Replaced otherwise: a certificate from before this script (no subjectAltName at all), one
# for an address the deployment no longer has, or one that has expired. A running siphon-sip reads the new
# pair on its next start.
#
# Not covered, because it cannot be known here: an IPv6 SIPHON_PBX_SIP_ADDRESS on a listener bound to the
# IPv4 wildcard, where siphon-sip advertises an address it detects from its own routing table.

set -eu

directory="${1:?usage: internal-certificate.sh <directory>}"
address="${SIPHON_PBX_SIP_ADDRESS:-}"
listen="${SIPHON_PBX_SIP_TLS_LISTEN:-}"
certificate="$directory/tls.crt"
key="$directory/tls.key"

if [ -z "$address" ]; then
  echo "internal certificate: SIPHON_PBX_SIP_ADDRESS is not set, so there is no address to cover" >&2
  exit 1
fi

# The host alone: brackets off an IPv6 literal.
unbracket() {
  host="$1"
  host="${host#[}"
  host="${host%]}"
  printf '%s' "$host"
}

# ip, dns or nothing: what kind of subjectAltName a host needs.
kind_of() {
  case "$1" in
    "") ;;
    *:*)
      case "$1" in
        *[!0-9A-Fa-f:.]*) echo dns ;;
        *) echo ip ;;
      esac
      ;;
    *[!0-9.]*) echo dns ;;
    *) echo ip ;;
  esac
}

hosts="$(unbracket "$address")"
if [ -n "$listen" ]; then
  # address:port, an IPv6 address bracketed. A wildcard bind advertises nothing of its own.
  bound="$(unbracket "${listen%:*}")"
  case "$bound" in
    "" | 0.0.0.0 | ::) ;;
    *) [ "$bound" = "$hosts" ] || hosts="$hosts $bound" ;;
  esac
fi

names="DNS:siphon-sip-internal"
for host in $hosts; do
  case "$(kind_of "$host")" in
    ip) names="$names,IP:$host" ;;
    dns) names="$names,DNS:$host" ;;
  esac
done

covers() {
  [ -s "$certificate" ] && [ -s "$key" ] || return 1
  openssl x509 -in "$certificate" -noout -checkend 0 >/dev/null 2>&1 || return 1
  for host in $hosts; do
    case "$(kind_of "$host")" in
      ip) check=-checkip ;;
      *) check=-checkhost ;;
    esac
    openssl x509 -in "$certificate" -noout "$check" "$host" 2>/dev/null | grep -q ' does match ' ||
      return 1
  done
}

if covers; then
  echo "internal certificate: kept, it already covers $hosts"
  exit 0
fi

# Written beside the pair and moved into place, so siphon-sip never reads half of one.
openssl req -x509 -newkey rsa:2048 -nodes -keyout "$key.new" -out "$certificate.new" -days 3650 \
  -subj "/CN=siphon-sip-internal" -addext "subjectAltName=$names" 2>/dev/null
mv "$key.new" "$key"
mv "$certificate.new" "$certificate"
echo "internal certificate: written for $names"
