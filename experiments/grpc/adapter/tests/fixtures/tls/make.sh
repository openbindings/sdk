#!/bin/sh
# Makes the TLS files of these tests again: two authorities, a server leaf for `localhost`
# and 127.0.0.1, and a client identity. Every key here is public and protects nothing.
# Valid for ten years from the day it ran. Needs OpenSSL 3.
set -eu
cd "$(dirname "$0")"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
key() { openssl genpkey -algorithm EC -pkeyopt ec_paramgen_curve:P-256 -out "$1" 2>/dev/null; }
authority() { # FILE NAME
  key "$work/$1.key"
  openssl req -x509 -new -key "$work/$1.key" -out "$1.pem" -days 3650 \
    -subj "/CN=$2" -addext 'basicConstraints=critical,CA:TRUE' -addext 'keyUsage=critical,keyCertSign'
}
leaf() { # FILE NAME USAGE EXTENSION
  key "$1-key.pem"
  openssl req -new -key "$1-key.pem" -out "$work/$1.csr" -subj "/CN=$2"
  printf 'basicConstraints=critical,CA:FALSE\nextendedKeyUsage=%s\n%s\n' "$3" "$4" >"$work/$1.ext"
  openssl x509 -req -in "$work/$1.csr" -CA ca.pem -CAkey "$work/ca.key" -set_serial "$5" \
    -days 3650 -extfile "$work/$1.ext" -out "$1.pem" 2>/dev/null
}
authority ca 'Public test authority, protects nothing'
authority other-ca 'Another public test authority, protects nothing'
leaf server 'Public test server' serverAuth 'subjectAltName=DNS:localhost,IP:127.0.0.1' 1
leaf client 'Public test client' clientAuth 'subjectAltName=DNS:client.example' 2
