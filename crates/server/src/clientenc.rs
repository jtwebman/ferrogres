//! Client encoding conversion at the protocol boundary: what pqformat.c's
//! `pq_getmsgstring` / `pq_sendstring` / `pq_sendcountedtext` do with
//! mbutils.c `pg_client_to_server` / `pg_server_to_client`.
//!
//! # Design (P1-346)
//!
//! Text inside the server is UTF8: `String`s and text Datums, whatever
//! `pg_database.encoding` says. The `wire` crate stays pure (protocol strings
//! are bytes in the peer's encoding); conversion happens here, in the server,
//! at the points where stock converts:
//!
//! - In: Query text and the statement/portal names of Parse, Bind, Describe,
//!   Close and Execute ([`Conv::frontend`], right after the message is read);
//!   Bind's text parameters (in `bind_message`, for the error context
//!   without a value, as `bind_param_error_callback` gives before the value
//!   is converted); fastpath text arguments; CopyFail's message. COPY data is
//!   transcoded by `query::copy` (its ENCODING option, else client_encoding),
//!   as copyfromparse.c / copyto.c do.
//! - Out: RowDescription column names, DataRow values in text format (and
//!   binary values whose send function uses `pq_sendtext`: text, varchar,
//!   name, json, jsonb, enums; see `tcop::to_binary`), ErrorResponse /
//!   NoticeResponse fields, ParameterStatus, NotificationResponse.
//!   CommandComplete is sent as is (stock too).
//!
//! [`Conv`] is the client encoding when it differs from the server's text
//! (`None` for UTF8 and SQL_ASCII clients and SQL_ASCII databases, where
//! stock converts nothing either), read from the GUCs at each send point so a
//! `SET client_encoding` takes effect at once, like SetClientEncoding. ASCII
//! values pass through untouched. The conversions are `types::mb`'s
//! (`to_utf8` / `from_utf8`, the tables P1-213 built for convert()).
//!
//! Failures behave as an `ereport(ERROR)` from `pg_server_to_client`: a
//! DataRow, RowDescription or notice that can't be converted fails the
//! statement; an ErrorResponse that can't be converted is replaced by the
//! conversion error (elog.c: the error raised while sending the first one is
//! the one the client gets). Where nothing can fail (ParameterStatus, NOTIFY
//! payloads, notices sent from a lock wait or COPY), non-ASCII bytes go out as
//! `?`, like `pq_send_ascii_string` in error recursion.
//!
//! # Non-UTF8 database encodings (P1-346b)
//!
//! Two ways were open: keep text Datums in the database encoding, or keep
//! them UTF8 and convert at the storage boundary. We convert at the storage
//! boundary (`storage::dbenc`): heap and btree tuples are formed with text
//! in `pg_database.encoding` and deformed back to UTF8, so pages (heap,
//! index, TOAST, catalogs) are stock's bytes, pageinspect and the page
//! oracles see what stock writes, and a stock-written LATIN1 database reads
//! correctly. Why not the other way: thousands of call sites treat text
//! Datums as `&str` (regex, LIKE, formatting, json, every input function),
//! and all of them would need per-encoding byte logic (`pg_mblen`); the
//! boundary is a handful of places and works for multibyte encodings
//! (slice c) unchanged, since `types::mb` has every table.
//!
//! What the choice costs, and how it is paid:
//! - functions of the stored bytes ask the catalog for the encoding
//!   (`CatalogSnapshot::encoding`): octet_length, md5(text), chr, ascii,
//!   convert_to/convert_from, pg_column_size, byteain/charin of non-ASCII
//!   literals, `\xE9` escapes (lexer `ServerEncoding`);
//! - input must exist in the database encoding: [`Conv`]'s second part
//!   checks client input (the `pg_client_to_server` conversion error), the
//!   lexer checks Unicode escapes, COPY FROM checks each line, and storage
//!   fails the same way as a last resort;
//! - C-collation order is the database bytes' order, which isn't UTF8's in
//!   encodings other than LATIN1 (`types::encoded_builtin`, through
//!   `collated_builtin`); libc single-byte collations still compare code
//!   points (P1-337's tables, keyed by code point, stay as they are);
//! - left as UTF8 (round-trips, not stock's bytes): text inside arrays,
//!   composites, jsonb, tsvector, domains over text, extension types;
//!   hashing (hashtext, hash indexes and partitions) sees
//!   UTF8 bytes; GIN/GiST/SP-GiST/BRIN keys stay UTF8; SQL_ASCII databases
//!   keep UTF8 text with character (not byte) semantics.
//! - shared catalogs (P9-45) store text in the cluster's encoding (the
//!   lowest-OID database's, `Cluster::db_encoding(0)`), stock's bytes when
//!   every database has initdb's encoding; startup user/database names are
//!   decoded from it. Stock stores the writing session's database bytes.
//!
//! `SET client_encoding` (and the startup packet's, `InitializeClientEncoding`)
//! accepts what has a pg_conversion to and from the database encoding.

use errors::PgError;
use std::borrow::Cow;
use wire::{BackendMessage as B, FrontendMessage as F};

/// The client encoding text must be converted to and from, if any, and the
/// database encoding input must be representable in (when the database
/// stores text in another encoding than the client's, [`storage::dbenc`]).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Conv(Option<&'static str>, Option<&'static str>);

impl Conv {
    /// For `client_encoding` and `server_encoding` as the GUCs show them.
    pub fn new(client: &str, server: &str) -> Conv {
        let client = catalog::encoding_name(catalog::encoding_by_name(client));
        let server = catalog::encoding_name(catalog::encoding_by_name(server));
        Conv(
            (!matches!(client, "UTF8" | "SQL_ASCII" | "") && server != "SQL_ASCII")
                .then_some(client),
            (types::mb::stored_differently(server) && client != server && client != "SQL_ASCII")
                .then_some(server),
        )
    }

    /// No output conversion.
    pub fn is_none(self) -> bool {
        self.0.is_none()
    }

    /// `pg_client_to_server` (validation of UTF8 input stays with the caller,
    /// unless the database encoding isn't UTF8).
    pub fn to_server(self, b: &[u8]) -> Result<Cow<'_, [u8]>, PgError> {
        if let (Some(c), Some(db)) = (self.0, self.1)
            && !b.is_ascii()
            && types::mb::has_direct(c, db)
        {
            // the database's bytes, as stock converts them (no UTF8 detour)
            let d = types::mb::convert(c, db, b)?;
            return Ok(Cow::Owned(types::mb::to_utf8(db, &d)?));
        }
        let out = match self.0 {
            Some(enc) if !b.is_ascii() => Cow::Owned(types::mb::to_utf8(enc, b)?),
            _ => Cow::Borrowed(b),
        };
        if let Some(db) = self.1
            && !out.is_ascii()
        {
            types::mb::from_utf8(db, &out)?;
        }
        Ok(out)
    }

    fn in_place(self, b: &mut Vec<u8>) -> Result<(), PgError> {
        if let Cow::Owned(v) = self.to_server(b)? {
            *b = v;
        }
        Ok(())
    }

    /// `pg_server_to_client`.
    pub fn to_client(self, b: &mut Vec<u8>) -> Result<(), PgError> {
        if let Some(enc) = self.0
            && !b.is_ascii()
        {
            *b = match self.1 {
                Some(db) if types::mb::has_direct(enc, db) => {
                    types::mb::convert(db, enc, &types::mb::from_utf8(db, b)?)?
                }
                _ => types::mb::from_utf8(enc, b)?,
            };
        }
        Ok(())
    }

    /// [`Self::to_client`], or `pq_send_ascii_string`'s `?` for each
    /// non-ASCII byte when the text can't be converted.
    pub fn to_client_or_ascii(self, b: &mut Vec<u8>) {
        if self.to_client(b).is_err() {
            for c in b.iter_mut().filter(|c| !c.is_ascii()) {
                *c = b'?';
            }
        }
    }

    /// The strings of a message just read (`pq_getmsgstring`).
    pub fn frontend(self, m: F) -> Result<F, PgError> {
        if self == Conv::default() {
            return Ok(m);
        }
        Ok(match m {
            F::Query(mut q) => {
                self.in_place(&mut q)?;
                F::Query(q)
            }
            F::Parse {
                mut name,
                mut query,
                param_types,
            } => {
                self.in_place(&mut name)?;
                self.in_place(&mut query)?;
                F::Parse {
                    name,
                    query,
                    param_types,
                }
            }
            F::Bind {
                mut portal,
                mut statement,
                param_formats,
                params,
                result_formats,
            } => {
                self.in_place(&mut portal)?;
                self.in_place(&mut statement)?;
                F::Bind {
                    portal,
                    statement,
                    param_formats,
                    params,
                    result_formats,
                }
            }
            F::Describe(t, mut n) => {
                self.in_place(&mut n)?;
                F::Describe(t, n)
            }
            F::Close(t, mut n) => {
                self.in_place(&mut n)?;
                F::Close(t, n)
            }
            F::Execute {
                mut portal,
                max_rows,
            } => {
                self.in_place(&mut portal)?;
                F::Execute { portal, max_rows }
            }
            m => m,
        })
    }

    /// A RowDescription or DataRow (all values text) in the client encoding.
    pub fn backend(self, m: B) -> Result<B, PgError> {
        if self.is_none() {
            return Ok(m);
        }
        Ok(match m {
            B::RowDescription(mut cols) => {
                for c in &mut cols {
                    self.to_client(&mut c.name)?;
                }
                B::RowDescription(cols)
            }
            B::DataRow(mut row) => {
                for v in row.iter_mut().flatten() {
                    self.to_client(v)?;
                }
                B::DataRow(row)
            }
            m => m,
        })
    }

    /// A ParameterStatus or NotificationResponse in the client encoding,
    /// `?` for non-ASCII bytes of a string that can't be converted.
    pub fn backend_or_ascii(self, m: B) -> B {
        match m {
            B::ParameterStatus {
                mut name,
                mut value,
            } => {
                self.to_client_or_ascii(&mut name);
                self.to_client_or_ascii(&mut value);
                B::ParameterStatus { name, value }
            }
            B::NotificationResponse {
                pid,
                mut channel,
                mut payload,
            } => {
                self.to_client_or_ascii(&mut channel);
                self.to_client_or_ascii(&mut payload);
                B::NotificationResponse {
                    pid,
                    channel,
                    payload,
                }
            }
            m => m,
        }
    }

    /// The NoticeResponse (or ErrorResponse) for `e`; Err if a field has no
    /// equivalent in the client encoding.
    pub fn notice(self, e: &PgError, cat: Option<&errors::Catalog>) -> Result<B, PgError> {
        let mut m = B::from_error_in(e, cat);
        if let B::ErrorResponse(f) | B::NoticeResponse(f) = &mut m {
            for (_, v) in f.iter_mut() {
                self.to_client(v)?;
            }
        }
        Ok(m)
    }

    /// [`Self::notice`], with non-ASCII bytes as `?` if it can't convert.
    pub fn notice_or_ascii(self, e: &PgError, cat: Option<&errors::Catalog>) -> B {
        let mut m = B::from_error_in(e, cat);
        if let B::ErrorResponse(f) | B::NoticeResponse(f) = &mut m {
            for (_, v) in f.iter_mut() {
                self.to_client_or_ascii(v);
            }
        }
        m
    }

    /// The ErrorResponse for `e`, or for the conversion error that sending
    /// it raises.
    pub fn error(self, e: &PgError, cat: Option<&errors::Catalog>) -> B {
        self.notice(e, cat)
            .unwrap_or_else(|e2| self.notice_or_ascii(&e2, cat))
    }
}

#[cfg(test)]
mod tests {
    use super::Conv;

    #[test]
    fn converts_both_ways() {
        assert!(Conv::new("UTF8", "UTF8").is_none());
        assert!(Conv::new("unicode", "UTF8").is_none());
        assert!(Conv::new("SQL_ASCII", "UTF8").is_none());
        assert!(Conv::new("LATIN1", "SQL_ASCII").is_none());
        let c = Conv::new("latin1", "UTF8");
        assert_eq!(&*c.to_server(b"caf\xe9").unwrap(), "café".as_bytes());
        let mut v = "café".as_bytes().to_vec();
        c.to_client(&mut v).unwrap();
        assert_eq!(v, b"caf\xe9");
        let mut v = "ā".as_bytes().to_vec();
        let e = c.to_client(&mut v).unwrap_err();
        assert_eq!(e.code, errors::sqlstate::UNTRANSLATABLE_CHARACTER);
        c.to_client_or_ascii(&mut v);
        assert_eq!(v, b"??");
        let s = Conv::new("SJIS", "UTF8");
        assert!(s.to_server(b"\x82").is_err());
        // input must exist in a non-UTF8 database encoding
        let l = Conv::new("UTF8", "LATIN1");
        assert!(l.is_none());
        assert_eq!(&*l.to_server("é".as_bytes()).unwrap(), "é".as_bytes());
        let e = l.to_server("ā".as_bytes()).unwrap_err();
        assert_eq!(e.code, errors::sqlstate::UNTRANSLATABLE_CHARACTER);
        let l = Conv::new("LATIN1", "LATIN1");
        assert_eq!(&*l.to_server(b"\xe9").unwrap(), "é".as_bytes());
    }
}
