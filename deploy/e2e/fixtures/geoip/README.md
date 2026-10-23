# Geo test databases

`GeoLite2-Country.mmdb` and `GeoLite2-ASN.mmdb` are two tiny databases in MaxMind's format, written by
`main.go` with MaxMind's own writer. They place the three RFC 5737 documentation networks and nothing else:

| Network           | Country | ASN     |
|-------------------|---------|---------|
| `192.0.2.0/24`    | `NL`    | 64496   |
| `198.51.100.0/24` | `DE`    | 64497   |
| `203.0.113.0/24`  | `RU`    | 64511   |

Loopback, the private ranges and every other address are unmapped, so siphon-pbx reads them as `UNK`. The
ASNs are from the documentation range (RFC 5398). The country codes are only labels for test networks;
none of these addresses is in any of those countries.

The Rust tests in `siphon-pbx-core` (`geo.rs`) and `siphon-pbx-api` read these files, and the telephony
end-to-end run mounts this directory as `SIPHON_PBX_GEOIP_DIR`. Nothing builds the generator: CI never
needs Go.

They are not MaxMind data and carry none of it. A real deployment uses the GeoLite2 or GeoIP2 databases the
operator downloads under their own MaxMind licence.

## Regenerating

From this directory, with Go in a container (any `golang` image with Go 1.26 or later):

```sh
mkdir -p "$HOME/.cache/geoip-fixture"
docker run --rm --user "$(id -u):$(id -g)" \
  -e HOME=/tmp -e GOTOOLCHAIN=local \
  -e GOMODCACHE=/cache/mod -e GOCACHE=/cache/build \
  -v "$HOME/.cache/geoip-fixture:/cache" -v "$PWD:/work" -w /work \
  golang:1.26-trixie go run .
```

The build epoch is fixed in `main.go`, so the same generator writes the same bytes; `go.sum` pins the
writer and what it depends on.

## The writer's licence

`github.com/maxmind/mmdbwriter` v1.2.0 is used only to write these files and is not part of siphon-pbx.

> This software is Copyright (c) 2020-2025 by MaxMind, Inc.
>
> This is free software, licensed under the Apache License, Version 2.0 or the MIT License, at your option.
