#!/bin/sh
# Regenerate the ssl TAP suite's X.509 v1 certificates and v1 CRLs as v3 / v2
# (rustls-webpki rejects v1 certs and v1 CRLs). Same keys, subjects, CAs and validity;
# runs upstream's own sslfiles.mk with a patched conf/cas.config in a scratch copy and
# stores the files that changed under tests/overrides/ssl/ssl/. scripts/tap.sh overlays them.
# Usage: tests/overrides/ssl/gen.sh   (needs OpenSSL 3.x: $OPENSSL or Homebrew's)
set -eu
root=$(cd "$(dirname "$0")/../../.." && pwd)
src=$root/upstream/src/test/ssl
out=$root/tests/overrides/ssl/ssl
OPENSSL=${OPENSSL:-$(ls /opt/homebrew/opt/openssl@3/bin/openssl /usr/bin/openssl 2>/dev/null | head -1)}
tmp=$(mktemp -d); trap 'rm -rf "$tmp"' EXIT
cp -R "$src/." "$tmp/"; cd "$tmp/ssl"
# the v1 certificates, CRLs and the files built from them go; keys and the v3 certs stay
rm -rf ./*.crl ./*-crldir root+*.crt both-cas-*.crt client+client_ca.crt server-cn-only+server_ca.crt \
  server-cn-only.crt server-ip-cn-only.crt server-no-names.crt server-revoked.crt \
  client.crt client-dn.crt client-long.crt client-revoked.crt client-revoked-utf8.crt
for c in root server client; do echo 01 > ${c}_ca.crlnum; done
cd ..
# v3 leaves (basicConstraints) and v2 CRLs (crlnumber extension)
python3 -I - <<'PY'
p = "conf/cas.config"
s = open(p).read()
for ca in ("root_ca", "server_ca", "client_ca"):
    s = s.replace(f"certificate = ./ssl/{ca}.crt\n", f"certificate = ./ssl/{ca}.crt\ncrlnumber = ./ssl/{ca}.crlnum\n", 1)
for ca in ("server_ca", "client_ca"):
    s = s.replace(f"[ {ca} ]\n", f"[ {ca} ]\nx509_extensions = leaf_ext\n")
s += "\n[ leaf_ext ]\nbasicConstraints = CA:false\n"
open(p, "w").write(s)
PY
touch ssl/*.crt   # existing certs count as up to date
make -f sslfiles.mk OPENSSL="$OPENSSL" sslfiles >make.log 2>&1 || { cat make.log; exit 1; }
rm -rf "$out"; mkdir -p "$out"
cd ssl
for f in *.crt *.crl; do cmp -s "$f" "$src/ssl/$f" || cp "$f" "$out/"; done
for d in *-crldir; do mkdir -p "$out/$d"; cp "$d"/* "$out/$d/"; done
ls "$out"
