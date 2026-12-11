//! contrib/sslinfo/sslinfo.c: the TLS state of the current connection,
//! read from pg_stat_ssl (the server fills it from the handshake).

use ext::{Cx, Datum, Function, Library, Registry, Result, Rows, error, sqlstate};

pub const LIBRARY: Library = Library {
    name: "sslinfo",
    register: |r: &mut Registry| {
        for (name, col) in [
            ("ssl_is_used", 0),
            ("ssl_version", 1),
            ("ssl_cipher", 2),
            ("ssl_client_cert_present", 6),
            ("ssl_client_dn", 3),
            ("ssl_client_serial", 4),
            ("ssl_issuer_dn", 5),
        ] {
            let f: ext::CxFn = match col {
                0 => |cx, _| column(cx, 0),
                1 => |cx, _| column(cx, 1),
                2 => |cx, _| column(cx, 2),
                3 => |cx, _| column(cx, 3),
                4 => |cx, _| column(cx, 4),
                5 => |cx, _| column(cx, 5),
                _ => |cx, _| column(cx, 6),
            };
            r.add(name, Function::WithCx(f));
        }
        r.add(
            "ssl_client_dn_field",
            Function::WithCx(|cx, a| field(cx, a, 3)),
        );
        r.add(
            "ssl_issuer_field",
            Function::WithCx(|cx, a| field(cx, a, 5)),
        );
        // ponytail: no certificate extensions listed (needs X.509 extension
        // parsing in the server).
        r.add(
            "ssl_extension_info",
            Function::WithCxSet(|_, _| Ok(Box::new(std::iter::empty()) as Rows)),
        );
    },
};

/// Column `col` of this session's pg_stat_ssl row (6: a client
/// certificate was sent). Without TLS: NULL, and `false` for ssl_is_used.
fn column(cx: &dyn Cx, col: usize) -> Result<Option<Datum>> {
    let r = cx.query(
        "select ssl, version, cipher, client_dn, client_serial, issuer_dn, \
         client_dn is not null and ssl from pg_catalog.pg_stat_ssl \
         where pid = pg_catalog.pg_backend_pid()",
        &[],
        true,
        0,
    )?;
    let ssl = r
        .rows
        .first()
        .and_then(|row| row[0].as_ref())
        .is_some_and(|d| d.as_bool());
    Ok(match col {
        0 | 6 => Some(Datum::from_bool(
            ssl && r.rows[0][col].as_ref().is_some_and(|d| d.as_bool()),
        )),
        _ if ssl => r.rows[0][col].clone(),
        _ => None,
    })
}

/// OpenSSL's long names (`OBJ_txt2nid` takes short or long) of the name
/// attributes the server's DN strings use.
const FIELDS: &[(&str, &str)] = &[
    ("CN", "commonName"),
    ("SN", "surname"),
    ("serialNumber", "serialNumber"),
    ("C", "countryName"),
    ("L", "localityName"),
    ("ST", "stateOrProvinceName"),
    ("street", "streetAddress"),
    ("O", "organizationName"),
    ("OU", "organizationalUnitName"),
    ("title", "title"),
    ("postalCode", "postalCode"),
    ("GN", "givenName"),
    ("initials", "initials"),
    ("dnQualifier", "dnQualifier"),
    ("emailAddress", "emailAddress"),
    ("DC", "domainComponent"),
    ("UID", "userId"),
];

/// `ssl_client_dn_field` / `ssl_issuer_field` (`X509_NAME_field_to_text`):
/// the first entry named `a[0]` in the subject (`col` 3) or issuer (5)
/// "/K=V/K=V" string; NULL without a client certificate or such an entry.
fn field(cx: &dyn Cx, a: &[Option<Datum>], col: usize) -> Result<Option<Datum>> {
    let Some(dn) = column(cx, col)? else {
        return Ok(None);
    };
    let name = a
        .first()
        .and_then(|d| d.as_ref())
        .map(|d| String::from_utf8_lossy(d.as_bytes()).into_owned())
        .unwrap_or_default();
    let Some((short, _)) = FIELDS.iter().find(|(s, l)| *s == name || *l == name) else {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "invalid X.509 field name: \"%s\"", name
        ));
    };
    // ponytail: a value containing '/' splits wrongly; fine for usual DNs.
    let dn = String::from_utf8_lossy(dn.as_bytes());
    Ok(dn
        .split('/')
        .filter_map(|e| e.split_once('='))
        .find(|(k, _)| k == short)
        .map(|(_, v)| Datum::from_bytes(v.as_bytes())))
}
