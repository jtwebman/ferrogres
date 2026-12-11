#!/bin/sh
# Regenerates the TLS test certificates (stock tests ssl_*): a CA, a server
# certificate for localhost/127.0.0.1, a client certificate for
# "ssltestuser", and an ML-DSA-65 self-signed server certificate. EC P-256
# keys, X.509 v3 (rustls refuses v1), valid 100 years. Needs OpenSSL 3.5+.
set -e
cd "$(dirname "$0")"
O=${OPENSSL:-openssl}
days=36500
$O req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -days $days \
  -subj "/CN=Ferrogres test CA" -keyout ca.key -out ca.crt \
  -addext basicConstraints=critical,CA:TRUE -addext keyUsage=critical,keyCertSign,cRLSign
sign() { # name subject ext
  $O req -new -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -subj "$2" \
    -keyout "$1.key" -out "$1.csr"
  printf '%s\n' "$3" > "$1.ext"
  $O x509 -req -in "$1.csr" -CA ca.crt -CAkey ca.key -CAcreateserial -days $days \
    -extfile "$1.ext" -out "$1.crt"
  rm "$1.csr" "$1.ext"
}
sign server "/CN=localhost" "subjectAltName=DNS:localhost,IP:127.0.0.1
extendedKeyUsage=serverAuth
basicConstraints=CA:FALSE"
sign client "/CN=ssltestuser/O=Ferrogres" "extendedKeyUsage=clientAuth
basicConstraints=CA:FALSE"
$O req -x509 -newkey mldsa65 -nodes -days $days -subj "/CN=localhost" \
  -keyout server-mldsa.key -out server-mldsa.crt \
  -addext subjectAltName=DNS:localhost,IP:127.0.0.1
# encrypted copy of server.key (ssl_passphrase_command test; passphrase secret1)
$O pkey -in server.key -aes256 -passout pass:secret1 -out server-enc.key
rm -f ca.srl
chmod 600 ./*.key
