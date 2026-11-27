#!/usr/bin/env bash
# Writes the TEST-ONLY certificates the XCAP listener's TLS tests use. Run from this directory; the output
# is committed, so this only needs running again to replace them. None of these keys protects anything.
#   ca            signs server and client
#   server        serverAuth, names 127.0.0.1 and ::1
#   client        clientAuth, signed by ca
#   other-ca      a second authority that signs only other-client
#   other-client  clientAuth, signed by other-ca: a client the listener must refuse
# The CA keys are removed after signing, so nobody can mint a certificate that chains to these.
set -euo pipefail
cd "$(dirname "$0")"
days=36500

authority() {
    openssl genpkey -algorithm EC -pkeyopt ec_paramgen_curve:P-256 -out "$1.key"
    openssl req -x509 -new -key "$1.key" -sha256 -days $days -subj "/CN=siphon-pbx test $1" \
        -addext "basicConstraints=critical,CA:TRUE" -addext "keyUsage=critical,keyCertSign,cRLSign" \
        -out "$1.crt"
}

leaf() {
    local name=$1 authority_name=$2 usage=$3 alternative=$4
    openssl genpkey -algorithm EC -pkeyopt ec_paramgen_curve:P-256 -out "$name.key"
    openssl req -new -key "$name.key" -subj "/CN=siphon-pbx test $name" -out "$name.csr"
    cat > "$name.ext" <<EXT
basicConstraints=critical,CA:FALSE
keyUsage=critical,digitalSignature
extendedKeyUsage=$usage
subjectAltName=$alternative
EXT
    openssl x509 -req -in "$name.csr" -CA "$authority_name.crt" -CAkey "$authority_name.key" -CAcreateserial \
        -days $days -sha256 -extfile "$name.ext" -out "$name.crt"
    rm "$name.csr" "$name.ext"
}

authority ca
authority other-ca
leaf server ca serverAuth "IP:127.0.0.1,IP:::1"
leaf client ca clientAuth "DNS:front-end.test"
leaf other-client other-ca clientAuth "DNS:front-end.test"
rm ca.key other-ca.key ca.srl other-ca.srl
