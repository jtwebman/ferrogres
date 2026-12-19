# Deviations from stock Postgres 19

Each entry: what differs, why, and which expected files (if any) are
patched under `tests/overrides/expected/`.

## CREATE DATABASE always copies files (no WAL_LOG strategy)

Stock 19 defaults to `STRATEGY = WAL_LOG`: it copies the template block by
block through shared buffers and WAL-logs each block. We have no WAL yet,
so both `WAL_LOG` and `FILE_COPY` (the option is still validated) copy the
template's directory file by file, plus the template's pages that are
modified in memory but not yet on disk. `pg_internal.init` is not copied
(WAL_LOG doesn't copy it either; it is rebuilt on connect).

What must still hold: the resulting directory is what stock expects to
open — the same relation files (every fork), `PG_VERSION` and
`pg_filenode.map` — and the pg_database row matches what stock writes
(`datfrozenxid`/`datminmxid`/`dathasloginevt`/`datcollversion` from the
template, `datacl` NULL). Stock opens it after our clean shutdown
(with `ignore_system_indexes = on`, like all our catalog writes: no
catalog index entries yet).

Not crash-safe: the copy is on disk right away but the pg_database row
only reaches disk at shutdown, so a crash leaves an orphan
`base/<oid>` directory (stock's FILE_COPY has the same window, narrowed by
`ForceSyncCommit`). DROP DATABASE removes the directory at commit.

No expected-file overrides.


## A write that waited for a lock on a changed partition can fail with 40001

A statement restarts on fresh catalogs when a relation lock it waited for
changed that relation (P2-42), but only while it has written nothing yet.
A multi-row INSERT that already wrote rows, COPY FROM (client data already
read) and an extended-protocol Execute with a row limit can't restart: if a
later leaf partition changed during the wait (TRUNCATE, new index, new
constraint), they fail with `could not serialize access due to concurrent
update` (40001) instead of writing with outdated catalogs. Stock picks up the
new catalogs mid-statement and succeeds.

No expected-file overrides.

## Message catalog: `client_lc_messages` and error field `I`

Messages are translated with upstream's `.po` files (`src/backend/po`,
`src/pl/plpgsql/src/po`), read from the source tree at run time. Default is
English, so every regress test is unaffected.

- **`lc_messages`** behaves as in stock (superuser-settable) and picks the
  language for the client, and for the server log once there is a logger. An
  unknown or non-`.po` language falls back to English (stock would reject a
  locale the OS lacks; we do no `setlocale` check).
- **`client_lc_messages`** (new, any user, default `''`): the client's
  language only. Empty means follow `lc_messages`. Hidden from SHOW ALL and
  `pg_settings` (flags `GUC_NO_SHOW_ALL | GUC_NOT_IN_SAMPLE`) so those outputs
  stay identical to stock; `SHOW client_lc_messages` works.
- **Field `I`** in every ErrorResponse/NoticeResponse: the stable message ID,
  the 64-bit FNV-1a hash of the English msgid (the singular for plural
  messages) as 16 lower-case hex digits. Stock uses no `I`; libpq ignores
  unknown fields, so psql and pg_regress output do not change.
- Field `S` (localized severity) is translated too, `V` stays English.

No expected-file overrides.

## No GEQO: a beam search past `geqo_threshold`

Stock plans a join problem of `geqo_threshold` (12) items or more with GEQO
(src/backend/optimizer/geqo), a genetic search seeded by `geqo_seed`. Its
plan is whatever join order that search happens to reach: on ties and
near-ties (a star of hash joins) a different seeded order, and it often
isn't the exhaustive search's plan. We run the exhaustive search
(`join_search_one_level`) level by level but keep only the 16 cheapest join
relations of each level (falling back to the full search if they lead to no
complete join). Plans of problems that size may differ from stock's;
results don't. With `geqo = off` both run the exhaustive search and plan
alike. The regression suite's GEQO tests (`geqo_threshold = 2` on two or
three items) keep every join relation, so they plan as the exhaustive search.

Problems of more than 63 items (stock: no limit) keep the FROM order of
nested loops.

No expected-file overrides.

## PL/Perl and PL/Python are not shipped

Stock builds `plperl`/`plperlu` and `plpython3u` when Perl and Python are
found, and check-world then runs src/pl/plperl (17 files), src/pl/plpython
(23 files) and the transform contrib modules bool_plperl, hstore_plperl,
jsonb_plperl, hstore_plpython, jsonb_plpython, ltree_plpython (10 tests).
Those tests check Postgres's glue to each interpreter (type conversion, SPI,
triggers, errors from inside Perl/Python), which only exists if we embed the
interpreters. We don't (owner decision 2026-12-09, Q6): `CREATE LANGUAGE
plperl` / `CREATE EXTENSION plpython3u` fail as on a stock build configured
without them. The server side those languages rely on (language handler,
SPI, triggers, DO, subtransactions, transforms) is covered by our own Rust
tests on the extension API (BACKLOG P8-7). scripts/contrib-regress.sh lists
the transform modules as "not shipped" and leaves them out of the total.
A PL/Python extension can come later on the public extension API (P8-8).

No expected-file overrides: the tests are not run.


## XML: our own parser, XPath 1.0 and XSLT 1.0 subset instead of libxml2/libxslt

The xml type, `xpath()`, `XMLTABLE`, the `*_to_xml` family and contrib
xml2's `xslt_process` run on the `xml` crate (plan.md, "XML in Rust"), not on
libxml2/libxslt. It is a default feature of the server crate (`xml`;
`--no-default-features` drops it and the type reports "unsupported XML
feature", as a stock build without libxml does). Output and error texts match a
stock server built with libxml2 2.9.13 and libxslt 1.1 for everything the
regression tests (`xml.sql`, `xmlmap.sql`, contrib `xml2`) exercise. What still
differs:

- **DTD declarations.** `<!ELEMENT>`, `<!ATTLIST>` and `<!NOTATION>` are skipped,
  so attribute defaults from an internal subset are not added to elements,
  attributes are not normalized by their declared type, and content models are
  not validated. `<!ENTITY>` is honoured (internal general entities, with
  libxml's expansion limits); external entities and DTDs are never loaded.
  Non-ASCII name-character tables are approximate.
- **`xml_recv`** (binary input) assumes the document is UTF-8 and parsed as
  CONTENT; it does not transcode from the declared `encoding`.
- **`xml_out`** skips the WARNING stock raises when a stored value is not
  well-formed under the current `xmloption`.
- **Extended protocol.** Constant XML expressions are folded, and their
  warnings raised, when we plan at Parse; stock does it at Bind/Execute, so
  such a warning can arrive before ParseComplete instead of after BindComplete.
- **XPath.** `id()` only knows `xml:id`; the DOCTYPE node is not on the child
  axis; unexpanded entity references have an empty string value; libxml's
  extension functions are absent. Expressions nested or chained deeper than
  5000 levels fail with "Recursion limit exceeded" (libxml 2.9.13's limit; the
  stack-depth check can trigger it earlier), and a document nested deeper than
  256 levels fails as with libxml ("Excessive depth in document").
- **XSLT (contrib xml2 `xslt_process` only).** A subset: templates, modes,
  priorities, apply-templates/call-template/with-param/param/variable,
  value-of/copy/copy-of, element/attribute/text/comment/processing-instruction,
  for-each/sort/if/choose, attribute value templates, strip/preserve-space and
  `xsl:output` method xml or text. Not implemented: `xsl:import`/`include`,
  `xsl:key`/`key()`, `xsl:number`, attribute sets, `namespace-alias`,
  `decimal-format`, `document()`, `disable-output-escaping`, HTML output, any
  output encoding other than UTF-8, equal-priority conflict tie rules,
  `xsl:attribute` namespaces without a prefix. Such stylesheets either fail
  ("failed to parse stylesheet") or have the instruction ignored, as libxslt
  does for unknown instructions. Template recursion stops at 3000 levels (or
  the stack-depth limit) with "failed to apply stylesheet".
- **contrib xml2** with a namespace error in a document returns NULL
  (not well-formed) where libxml's lax parser would keep the tree; the XPath
  syntax-error DETAIL lacks earlier libxml warnings.
- **`cursor_to_xmlschema`** detects non-row cursors by an empty column list;
  a missing type gives an empty name instead of a cache lookup error.

No expected-file overrides: `xml.out`, `xmlmap.out` and `xml2.out` match.

## Post-quantum only: classical crypto refused by default (P9-21)

Owner decision 2026-12-10 (plan.md "Post-quantum only for TLS and passwords").
Stock allows md5 passwords; we refuse them unless the postmaster-only
parameter `ferrogres.allow_classical_crypto` is on (`-c` or
postgresql.conf; hidden from SHOW ALL and the sample config).

- **Startup check** (before recovery for config items, after it for
  catalogs): `password_encryption = md5` set in postgresql.conf (file and
  line listed) or on the command line, and roles whose `pg_authid` password
  is an md5 hash. Items with the flag off: FATAL (SQLSTATE 0A000) listing
  all of them with a HINT naming the flag, exit status 1. With the flag: one
  WARNING per item. With `ssl = on`, each classical group in `ssl_groups`
  and an `ssl_min_protocol_version` (or `ssl_max_protocol_version`) below
  TLSv1.3 are items too (`crates/server/src/classical.rs`); a reload with
  such settings and no flag logs the refusal and "SSL configuration was not
  reloaded", keeping the old TLS configuration.
- **pg_hba.conf (P9-2):** an `md5` line, and a cleartext `password` line
  on anything but `hostssl` (BACKLOG Q11(b): a password in the clear only
  inside ML-KEM TLS), are startup-check items ("md5 authentication in
  \"FILE\" line N", "password authentication without TLS in ..."). Without
  the flag a reload whose new pg_hba.conf has such a line logs the same
  refusal (LOG) and "FILE was not reloaded", keeping the old rules, as a
  parse error does. With the flag both methods work as in stock (an md5
  line still does SCRAM for a SCRAM secret).
- **SCRAM:** `SCRAM-SHA-256`, and `SCRAM-SHA-256-PLUS`
  (tls-server-end-point channel binding) over TLS, as in stock. SASLprep checks only control,
  private-use and non-character code points as prohibited output (not
  RFC 3454's C.6-C.9 tables or the bidi rule), so such a non-ASCII
  password is hashed normalized where libpq uses it unchanged.
- **Mock SCRAM salt** (unknown roles) hashes a nonce made at each server
  start, not pg_control's `mock_authentication_nonce`, so it changes across
  restarts.
- **Not in this build** (`invalid authentication method "%s": not
  supported by this build`, which is also what a stock server built
  without those libraries says, e.g. our reference build for gss/sspi/pam/bsd):
  - `gss` and `sspi`, and GSS encryption (`hostgssenc` lines log
    "hostgssenc record cannot match because GSSAPI is not supported by this
    build"; an encryption request from libpq's `gssencmode` is answered
    'N', as by stock without GSSAPI): no Kerberos library, and Kerberos'
    key exchange and GSS-API wrapping are classical crypto (plan.md
    "Post-quantum only"); `sspi` is Windows-only. `krb_realm`,
    `include_realm`, `compat_realm` and `upn_username` give "authentication
    option \"%s\" is only valid for authentication methods gssapi and
    sspi" as on stock.
  - `pam` and `bsd` (no PAM/BSD auth library binding).
- **`ldap`** (P9-16b): our own LDAPv3 client (`crates/server/src/auth/ldap.rs`,
  no libldap): simple bind, search, StartTLS, unbind; filters parsed as
  OpenLDAP does. Post-quantum: an `ldap` line on anything but `hostssl`
  ("LDAP authentication without TLS in ...": the client sends the
  password in the clear) and one without `ldapscheme=ldaps`/`ldaptls=1`
  ("LDAP server connection without TLS (ldaps or ldaptls) in ...": we send
  it on to the LDAP server in the clear) are startup-check items, like a
  cleartext `password` line. TLS to the LDAP server is rustls with the
  hybrid ML-KEM groups and TLS 1.3 only (classical groups and TLS 1.2 too
  with `ferrogres.allow_classical_crypto`), so an LDAP server whose TLS
  library lacks ML-KEM can't be reached over TLS. Of libldap's settings
  only the `LDAPTLS_REQCERT` (`never`/`allow` = no certificate check, else
  `demand`) and `LDAPTLS_CACERT` environment variables are read
  (no ldap.conf/.ldaprc; without `LDAPTLS_CACERT` the system CA bundle
  /etc/ssl/cert.pem or its Linux equivalents); with no certificate check
  the handshake signature isn't checked either. Every connect, read and
  write gives up after `authentication_timeout` (libldap: no timeout).
  Without `ldapserver`, the `_ldap._tcp.<domain>` SRV records come from a
  UDP query to the nameservers of /etc/resolv.conf (no TCP fallback,
  same-priority records heavier first instead of RFC 2782's random
  weighting), and a base DN that isn't valid DN syntax isn't refused
  ("could not extract domain name from ldapbasedn" never appears).
  `ldapurl` parses as the reference build's libldap 2.4 (macOS): a port
  out of 1..65535 is accepted (and then reaches no server); OpenLDAP 2.5+
  refuses it. The `ldap_password_hook` (src/test/modules/ldap_password_func)
  isn't there: C modules can't load (TAP `ldap_password_func` skipped).
- **`ident`** (P9-16) asks the client host's port 113 without first
  binding to the address the client connected to (the kernel picks the
  source address; differs only when the server listens on an IP alias).
- **`oauth`** (P9-16): validator modules are Rust libraries on the public
  extension API (`ext::hooks::OAuthValidator`, registered with
  `Registry::oauth_validator`; C modules can't load), named in
  `oauth_validator_libraries` by their library name. The module's
  `startup` runs per connection and `shutdown` right after the exchange
  (stock: at the end of the backend's authentication memory context).
  Its own parameters are read as set in the configuration files (the
  module isn't loaded into the postmaster). The test modules of
  src/test/modules/oauth_validator (`validator`, `fail_validator`,
  `magic_validator`) are in contrib's test-only libraries. Post-quantum:
  an `oauth` line on anything but `hostssl` is a startup-check item
  ("OAuth bearer tokens without TLS in ..."), like a cleartext
  `password` line: the bearer token is a credential in the clear.
- Host names in the address field never match (no reverse DNS) and
  `samenet` never matches (no interface netmasks); `samehost` does.
- **Runtime without the flag:** `SET`/`set_config`/`ALTER SYSTEM`/`ALTER
  ROLE ... SET` of `password_encryption = 'md5'`, and storing an md5 hash
  (`CREATE/ALTER ROLE ... PASSWORD 'md5...'` or md5 encryption), fail with
  SQLSTATE 0A000 and a HINT naming the flag. Plain unencrypted connections do
  not count.
- Every harness that starts ferrogres (stock tests, `ferro-regress.sh`,
  `isolation.sh`, `contrib-regress.sh`, `ferro-direct.sh`, `qfuzz.sh`,
  `crashtest`) passes `-c ferrogres.allow_classical_crypto=on`, so stock's
  expected output still applies; no expected-file overrides.

## TLS: rustls with post-quantum key exchange (P9-3)

Stock links OpenSSL; we use rustls with the aws-lc-rs crypto provider
(BACKLOG Q7; a Cargo feature `tls`, on by default; a build without it
answers SSLRequest with 'N' and refuses `ssl = on`). plan.md "Post-quantum
only":

- **Defaults:** `ssl_groups` is `X25519MLKEM768:SecP256r1MLKEM768` (stock:
  `X25519:prime256v1`) and `ssl_min_protocol_version` is `TLSv1.3` (stock:
  `TLSv1.2`). These are the boot values (SHOW, pg_settings boot_val and
  reset_val) when the server starts without `ferrogres.allow_classical_crypto`;
  with the flag on the command line they are stock's (`X25519:prime256v1`,
  `TLSv1.2`), decided before postgresql.conf is read, so SHOW shows what is
  offered. Explicit settings are honoured either way. Classical groups / TLS 1.2 are startup-check items (see
  above); with `ferrogres.allow_classical_crypto` they are offered as
  configured (rustls has X25519, P-256, P-384 for TLS 1.2 and 1.3). Clients
  whose TLS library has no ML-KEM (libpq on OpenSSL before 3.5) can't
  connect over TLS to a default server.
- **`ssl_groups` names:** OpenSSL's names (case-insensitive, `:`/`/`
  separated, `?`/`*` prefixes ignored). Names OpenSSL knows that aws-lc-rs
  lacks (`SecP384r1MLKEM1024`, `X448MLKEM1024`, `secp521r1`, `X448`,
  `ffdhe*`, brainpool) are skipped; unknown names, or nothing usable, fail
  with stock's "could not set group names specified in ssl_groups". Pure
  `MLKEM768`/`MLKEM1024` are accepted (post-quantum, not classical).
- **Protocol versions:** TLSv1 and TLSv1.1 are "not supported by this
  build" (rustls has TLS 1.2 and 1.3 only).
- **Ciphers:** `ssl_ciphers` (OpenSSL TLS 1.2 cipher strings) is accepted and
  ignored: rustls has only ECDHE AEAD suites. `ssl_tls13_ciphers` filters
  the TLS 1.3 suites by their IANA names. `ssl_prefer_server_ciphers`,
  `ssl_dh_params_file` and `ssl_ecdh_curve` have no effect. pg_stat_ssl's
  TLS 1.2 cipher names are rustls's IANA names
  (`TLS_ECDHE_ECDSA_WITH_AES_256_GCM_SHA384`), not OpenSSL's.
- **Certificates:** server certificates may be RSA, ECDSA, Ed25519 or ML-DSA
  (BACKLOG Q11(a)). rustls/webpki accept only X.509 v3 client certificates
  and v2 CRLs: an X.509 v1 client certificate fails the handshake, and a v1
  CRL in `ssl_crl_file`/`ssl_crl_dir` stops the server ("could not load root
  certificate file ...: provided CRL could not be parsed"). `ssl_crl_dir`
  reads every `*.r*` file of the folder. Client certificates must carry the
  clientAuth extended key usage if they have one.
- **Not supported:** TLS session resumption (each connection does a full
  handshake). `ssl_library` shows `OpenSSL` on purpose: stock's own tests
  and tools compare it with the library name stock reports, and nothing
  keys off the real library (P9-25).
- **`ssl_passphrase_command` (P9-25):** decrypts PKCS#8 encrypted keys
  (`BEGIN ENCRYPTED PRIVATE KEY`, PBES2: PBKDF2 with SHA-1/256/384/512 and
  AES-128/256-CBC, what OpenSSL 3 writes), nothing else: the old
  `Proc-Type: 4,ENCRYPTED` PEM, PBES1 and scrypt fail with "unsupported".
  A wrong passphrase gives "bad decrypt"; an encrypted key without a
  command at start "bad password read" (stock would prompt on the
  terminal). On a reload a failing command fails the reload (stock logs
  the command's failure and then fails on the empty passphrase), and `%f`
  is accepted in the command (stock rejects it).
- **`ssl_sni` / pg_hosts.conf (P9-25):** per stock (`*`, `/no_sni/`, host
  lists, `@file` includes, per-host CA and passphrase command, the "SNI
  remains on/off" WARNING on a failed reload). Alerts: an unknown name with
  no `*` entry gets `unrecognized_name`, no name and no `*`/`/no_sni/`
  entry `handshake_failure`. rustls refuses a ClientHello whose
  `server_name` is not a valid DNS name (alert `illegal_parameter`, "peer
  misbehaved: ServerNameMustContainOneHostName"), OpenSSL accepts any
  string and falls back to the `*` host: libpq sends `host` as the name, so
  a Unix socket directory used as `host` together with `hostaddr` (what
  the TAP harness's PGHOST does) fails with `sslsni=1`.
- **Client certificate failures** are logged as stock does ("Client
  certificate verification failed at depth N: ..." plus subject, serial
  and issuer as DETAIL) for revoked, unknown-issuer, expired and not-yet-valid
  certificates; other rustls verification errors show rustls's name for the
  reason.
- **`ssl_crl_dir`** that doesn't exist is no error (OpenSSL looks the
  directory up at verification time).
- **RSA-PSS keys** (`openssl genpkey -algorithm rsa-pss`, certificates
  whose key is `rsassaPss`) are not loadable: aws-lc-rs takes RSA keys
  with the rsaEncryption OID only ("could not load private key file ...:
  failed to parse private key as RSA, ECDSA, or EdDSA").
- **sslinfo** reads pg_stat_ssl: `ssl_extension_info()` returns no rows,
  and `ssl_client_dn_field`/`ssl_issuer_field` know only the usual name
  attributes (CN, O, OU, C, L, ST, emailAddress, DC, UID, ...); other
  OpenSSL names are "invalid X.509 field name".
- **Messages:** OpenSSL's reasons in "could not accept SSL connection: %s"
  and the load errors are rustls's texts (e.g. `peer is incompatible:
  NoKxGroupsInCommon`).
- **TAP `src/test/ssl` (PG_TEST_EXTRA=ssl) and its certificates:**
  upstream's committed PKI has X.509 v1 leaf certificates (client.crt,
  client-dn, client-long, client-revoked*, server-cn-only, server-ip-cn-only,
  server-no-names, server-revoked) and v1 CRLs, which rustls-webpki rejects
  (it needs v3 certificates and v2 CRLs with a CRL number; verified in
  rustls-webpki 0.103: `parse_crl` requires version 2, certificate parsing
  version 3, no switch). `tests/overrides/ssl/gen.sh` regenerates them with
  upstream's own `sslfiles.mk` (same keys, subjects, CAs, validity; the
  leaves gain `basicConstraints = CA:false`, the CRLs a CRL number) into
  `tests/overrides/ssl/ssl/`, and `scripts/tap.sh` runs the suite from a
  copy of `src/test/ssl` with those files laid over `ssl/` (any
  `tests/overrides/<suite>/<dir>/` works the same way). The serial numbers
  differ from upstream's (the tests match them with `\d+`). Remaining
  failures of 002 and 003 and 004: 002 `server-rsapss` (RSA-PSS keys, above);
  003 "extract extension from cert" (`ssl_extension_info()` returns no
  rows); 004 the connections without `host=` that send the Unix socket
  directory as SNI (see ssl_sni above).

## BASE_BACKUP: no server-side compression, no page checksum verification during backup (P9-5a)

`BASE_BACKUP ... COMPRESSION 'gzip'|'lz4'|'zstd'` (pg_basebackup
`--compress server-*`) validates the compression detail like a stock build
with all three libraries, then fails with stock's message for a build
without the library ("invalid compression specification: this build does
not support compression with gzip"). Client-side compression
(`--compress client-*`, `-z`) works: pg_basebackup does it.

The backup doesn't verify page checksums (pages are written with checksums
when the cluster has them, but basebackup.c's verify-on-send is not done):
`VERIFY_CHECKSUMS` is accepted and ignored, and corrupted pages give no
"checksum verification failed" WARNING. `INCREMENTAL` fails as on a stock
server with `summarize_wal = off`; `UPLOAD_MANIFEST` is not implemented.

No expected-file overrides.

## initdb (P9-7b)

Our own `initdb` (`crates/initdb`, binary `target/<profile>/initdb`, next to
`ferrogres`; it finds the server as `postgres` or `ferrogres` in its own
directory and the share files in `-L`, `../share/postgresql`, or, in a dev
build, `build/pg-install/share/postgresql` of an ancestor directory, the
stock install `scripts/build-upstream.sh` makes). Same options, output text,
file contents and post-bootstrap order as initdb.c, except:

- **No classical authentication.** `-A md5` / `--auth-host=md5` /
  `--auth-local=md5` is refused ("md5 authentication is not supported for
  \"host\" connections; use scram-sha-256"), and so is `password` (a
  cleartext password line outside `hostssl` is a startup-check item, see the
  post-quantum section). Without `-A`, local connections are `trust` (with
  stock's warning) and host connections are `scram-sha-256` (stock: `trust`
  for both). `password_encryption` is never set to md5.
- `-W/--pwprompt` is refused ("password prompt is not supported"); use
  `--pwfile`.
- The default time zone is TZ or where `/etc/localtime` points when the
  share directory has that zone, else GMT (stock also matches the C
  library's local time against every zone); `dynamic_shared_memory_type`
  is always `posix`; the `max_connections`/`shared_buffers` probe succeeds on
  its first try (`ferrogres --check` has no shared memory to run out of).
- `--sync-method=syncfs` syncs file by file (Linux) / is refused (elsewhere).
- Signals (INT/TERM) are not trapped: an interrupted run leaves the folder
  as it was (use `-n`/`--no-clean` semantics by hand).

The server side: `ferrogres -V`, `--help`, `--describe-config`, `--check`
and `-C name` answer like postgres. `--describe-config` prints stock's
quirk (booleans FALSE, numbers 0 as reset values before GUC initialization),
and differs only in the post-quantum defaults of `ssl_groups` and
`ssl_min_protocol_version`.

## Query identifiers: same grouping, different numbers (P8-19)

`compute_query_id` jumbles our own analyzed Query tree (and utility parse
trees) with our own node tags and field encoding, so `queryid` values
(pg_stat_statements, `EXPLAIN VERBOSE`'s `Query Identifier`,
pg_stat_activity.query_id) are not the numbers
stock computes for the same statement. What must hold, and is tested
(`query_id_stat_statements`): which statements share an identifier, and
the normalized query text (`$n` placeholders, squashed IN lists).

pg_stat_statements keeps its query texts in its shared table, not in
`pg_stat_tmp/pgss_query_texts.stat`, and its dump file
`pg_stat/pg_stat_statements.stat` (written at a clean shutdown with
`pg_stat_statements.save`, read and removed at startup) is in our own
format: stock ignores ours and we ignore stock's. JIT columns are zero
(no JIT), and so are the I/O times, temporary-file blocks and
`wal_buffers_full`; planning and utility statements count no blocks or
WAL (only the executor reports them). A cursor's statement is counted
when it is declared (stock: when the portal is dropped), without the
rows or time of its FETCHes.

No expected-file overrides.

## Logical replication: no parallel apply; subtransactions in WAL (P9-34a)

A subscription with `streaming = parallel` (the default) is applied as
with `streaming = on`: our apply worker asks the publisher for `streaming
'on'`, spools each streamed transaction to a temporary file under
`base/pgsql_tmp` and applies it at its stream commit. No parallel apply
workers are started, so their log lines (`finished processing the STREAM
COMMIT command`, ...) and the leader/parallel-worker deadlock reports
never appear, and `max_parallel_apply_workers_per_subscription` does
nothing.

With `wal_level = logical`, a subtransaction that gets an xid logs an
`XLOG_XACT_ASSIGNMENT` record naming its top-level transaction (stock
tags the subtransaction's first record with its top-level xid instead).
Both tell logical decoding which top-level transaction to stream a
subtransaction's changes with; stock reads ours. Multi-insert rows other
than the last on a page carry an extra `xl_heap_insert` flag bit (`0x40`)
that stock ignores.

No expected-file overrides.

## Shared catalogs store text in the cluster encoding (P9-45)

Stock writes the bytes of the writing session's database encoding into
shared catalogs (pg_authid, pg_database, pg_tablespace, pg_subscription,
pg_shdescription ...), so a name created in a LATIN1 database reads as
invalid bytes from a UTF8 one. Ours stores them in the cluster encoding
(that of the lowest-OID database, template1 or template0, i.e. initdb's)
and converts to and from each session's: when every database has initdb's
encoding (the usual case, and TAP pg_dump/010) the bytes are stock's.
The startup packet's user and database names are decoded from that
encoding. In a database of another encoding, a name with characters the
cluster encoding lacks fails with the conversion error (stock stores it),
and a name longer than 63 bytes in the cluster encoding is clipped to 63
there (stock keeps the session's 63 bytes), so such a role is not found
again under the longer name it was created with. Text inside arrays in
shared catalogs (pg_db_role_setting.setconfig) stays UTF8.

No expected-file overrides.

## src/test/modules: C-internals-only modules are not run

`scripts/modules-regress.sh` runs the src/test/modules pg_regress tests that need only SQL
(commit_ts, test_extensions, test_pg_dump, unsafe_tests). These test C code or the C extension
API (a `.so` loaded into the backend), which a Rust server cannot load; the list is
`SUITE_SKIP` in that script. No expected-file overrides.

- test_binaryheap, test_bitmapset, test_bloomfilter, test_ginpostinglist, test_integerset,
  test_lfind, test_radixtree, test_rbtree, test_tidstore, test_dsa: SQL wrappers around
  PostgreSQL's C data structure libraries (lib/, nodes/, access/), which we do not have.
- test_regex, test_predtest, test_saslprep: wrappers around C internals (regex engine
  structures, predtest.c, SASLprep in common/) with their own Rust implementations tested elsewhere.
- test_resowner, test_shm_mq, test_dsm_registry, test_lwlock_tranches, test_slru: shared memory,
  ResourceOwner and LWLock C APIs, which we have no equivalent of. (test_slru, dummy_seclabel,
  test_custom_stats and test_shmem exist as Rust modules for their TAP tests; test_slru's
  `test_slru_page_*` functions, which drive a module-owned SLRU, raise "not supported". Its
  001_multixact skips in stock's build (no injection points); `scripts/tap.sh` sets
  `enable_injection_points=yes` for it and it passes 2/2. test_aio: see "Synchronous I/O" below. dummy_seclabel's pg_regress file stays skipped (stock can't build the
  module); the stock test `dummy_seclabel` runs it against upstream's expected output.)
- test_copy_callbacks, test_custom_types, test_ddl_deparse, test_parser, test_oat_hooks,
  test_rls_hooks, dummy_index_am, dummy_seclabel, plsample, spgist_name_ops: C hooks, index AM,
  opclass, PL handler and parser callbacks (extension-API C code).
- test_cplusplusext: checks that C++ extensions compile.

## Synchronous I/O: test_aio acts out AIO, no I/O workers (P8-21b)

Ferrogres reads and writes relation blocks synchronously (stock's `io_method=sync`
for every setting of `io_method`): there are no AIO handles, batches, read streams
or I/O worker processes. src/test/modules/test_aio is a Rust module
(`crates/contrib/src/test_aio.rs`) on the public ext API that does what its
functions' I/O would do: `read_rel_block_ll` reads through smgr and checks and
reports the blocks as bufmgr.c's readv completion does (`zero_on_error`,
`zero_damaged_pages`, `ignore_checksum_failure`, per-block LOG lines, checksum
failure counts); `read_buffers` / `read_stream_for_blocks` read through the pool
and report hits and combined misses as `StartReadBuffers` would; the AIO handle
and batch API is a per-session flag pair (a leaked batch is warned about at the
end of the statement, not of the transaction: notices of our transaction
callbacks only reach the server log); buffer ids are the module's own;
`buffer_call_start_io` / `_terminate_io` keep an "I/O in progress" table other
sessions wait on (wait event `BufferIo`). The `inj_io_*` functions raise "not
supported" (their tests are skipped without injection points, as in stock's
build).

TAP test_aio/001_aio passes 463 of 485 (004_read_stream and 003_initdb all).
What fails:
- `zero_damaged_pages` and `ignore_checksum_failure` act only in test_aio's own
  reads, not in the buffer manager's (scans error out on the damaged page;
  8 + 4 tests), and a page zeroed by one session's read isn't left in the pool
  for the next (4 tests). Backlog P8-21d.
- CREATE DATABASE copies files (see the first section), so a damaged template
  page is not found (6 tests).
- test_aio/002_io_workers (19 of 22 fail): it counts `io worker` processes in
  pg_stat_activity and kills one with `pg_ctl kill INT`; there are no I/O
  workers, and sessions are threads (next section).

## Sessions are threads: TAP tests can't SIGSTOP one walsender (P9-50)

TAP recovery/019_replslot_limit freezes a walsender (and walreceiver) with
`kill 'STOP'` so its slot falls behind while still active; here a session is
a thread of the one server process (its pid in pg_stat_activity is not an OS
pid), so the signal reaches nothing. The patched copy
`tests/overrides/recovery/t/019_replslot_limit.pl` holds the walsender in
the injection point `walsender-loop` (attached `wait`, then woken) instead;
everything else in the test is stock's. The point exists only in builds
with the `injection-points` feature (`test-libs`).

## Sessions are threads: TAP tests can't kill one backend (P9-52c)

TAP recovery/013_crash_restart and 022_crash_temp_files kill one backend
(`pg_ctl kill QUIT|KILL` with the pid from `pg_backend_pid()`) and expect
the postmaster to end every session, run crash recovery and accept
connections again. Here that pid names a session thread (deliberately above
any real pid, so the signal reaches nothing). The patched copies
`tests/overrides/recovery/t/013_crash_restart.pl` and
`022_crash_temp_files.pl` call `injection_points_kill_backend(pid, signo)`
(ours, in the injection_points extension; it does nothing in builds without
the `injection-points` feature) instead: the server treats that backend as
dead of the signal (log "server process (PID %d) was terminated by signal
%d", then the same crash restart a PANIC starts). The session asking ends in
that restart too, possibly before psql reads its result; the override
counts that as sent. Every other assertion is stock's. Client-visible
difference: the killed session's client gets "terminating connection
because of crash of another server process" (stock: nothing after SIGKILL,
"unexpected SIGQUIT signal" after SIGQUIT); both tests accept either.

## EXPLAIN: no "Planning: Buffers" line (P5-80)

Stock's planner reads pg_class/pg_attribute/pg_index and statistics through
the buffer pool (syscache misses), so `EXPLAIN (ANALYZE, BUFFERS)` often
prints a `Planning:` section with `Buffers: shared hit=N`. Our catalog is
in memory, so planning touches no counted buffers and, as stock does when
the counts are zero, the line is not printed. We don't invent counts.

No expected-file overrides (regression tests that show it mask or omit it).
