use crate::*;
use errors::{Severity, args, error, report, sqlstate};

fn b(s: &str) -> Vec<u8> {
    s.as_bytes().to_vec()
}

fn frontend_samples() -> Vec<FrontendMessage> {
    use FrontendMessage as M;
    vec![
        M::Bind {
            portal: b("p1"),
            statement: b("s1"),
            param_formats: vec![0, 1],
            params: vec![Some(b("42")), None, Some(vec![])],
            result_formats: vec![1],
        },
        M::Bind {
            portal: vec![],
            statement: vec![],
            param_formats: vec![],
            params: vec![],
            result_formats: vec![],
        },
        M::Close(Target::Statement, b("s1")),
        M::Close(Target::Portal, vec![]),
        M::CopyData(vec![0, 1, 2, 255]),
        M::CopyDone,
        M::CopyFail(b("oops")),
        M::Describe(Target::Statement, b("s1")),
        M::Describe(Target::Portal, b("p1")),
        M::Execute {
            portal: b("p1"),
            max_rows: 0,
        },
        M::Execute {
            portal: vec![],
            max_rows: 100,
        },
        M::Flush,
        M::FunctionCall {
            oid: 1598,
            arg_formats: vec![1],
            args: vec![Some(vec![0, 0, 0, 7]), None],
            result_format: 1,
        },
        M::AuthResponse(b("secret\0")),
        M::password(b"secret"),
        SaslInitialResponse {
            mechanism: b("SCRAM-SHA-256"),
            data: Some(b("n,,n=,r=abc")),
        }
        .to_message(),
        SaslInitialResponse {
            mechanism: b("SCRAM-SHA-256"),
            data: None,
        }
        .to_message(),
        M::AuthResponse(b("c=biws,r=abc,p=xyz")), // SASLResponse
        M::AuthResponse(vec![]),
        M::Parse {
            name: b("s1"),
            query: b("select $1::int"),
            param_types: vec![23, 0],
        },
        M::Parse {
            name: vec![],
            query: b("select 1"),
            param_types: vec![],
        },
        M::Query(b("select 1;")),
        M::Query(vec![]),
        M::Sync,
        M::Terminate,
    ]
}

fn backend_samples() -> Vec<BackendMessage> {
    use Authentication as A;
    use BackendMessage as M;
    let copy = CopyResponse {
        format: 0,
        column_formats: vec![0, 0],
    };
    vec![
        M::Authentication(A::Ok),
        M::Authentication(A::KerberosV5),
        M::Authentication(A::CleartextPassword),
        M::Authentication(A::Md5Password { salt: [1, 2, 3, 4] }),
        M::Authentication(A::Gss),
        M::Authentication(A::GssContinue(vec![9, 8, 7])),
        M::Authentication(A::Sspi),
        M::Authentication(A::Sasl(vec![b("SCRAM-SHA-256-PLUS"), b("SCRAM-SHA-256")])),
        M::Authentication(A::Sasl(vec![])),
        M::Authentication(A::SaslContinue(b("r=abc,s=xyz,i=4096"))),
        M::Authentication(A::SaslFinal(b("v=xyz"))),
        M::BackendKeyData {
            pid: 1234,
            key: vec![1, 2, 3, 4],
        },
        M::BackendKeyData {
            pid: 1234,
            key: vec![7; 32],
        },
        M::BackendKeyData {
            pid: -1,
            key: vec![7; 256],
        },
        M::BindComplete,
        M::CloseComplete,
        M::CommandComplete(b("INSERT 0 1")),
        M::CopyData(b("1\tfoo\n")),
        M::CopyDone,
        M::CopyInResponse(copy.clone()),
        M::CopyOutResponse(CopyResponse {
            format: 1,
            column_formats: vec![1],
        }),
        M::CopyBothResponse(CopyResponse {
            format: 0,
            column_formats: vec![],
        }),
        M::DataRow(vec![Some(b("1")), None, Some(vec![])]),
        M::DataRow(vec![]),
        M::EmptyQueryResponse,
        M::ErrorResponse(vec![(b'S', b("ERROR")), (b'C', b("42601")), (b'M', b("x"))]),
        M::NoticeResponse(vec![(b'S', b("NOTICE")), (b'Z', b("unknown field kept"))]),
        M::FunctionCallResponse(Some(vec![0, 0, 0, 1])),
        M::FunctionCallResponse(None),
        M::NegotiateProtocolVersion {
            newest_minor: 2,
            unrecognized: vec![b("_pq_.foo"), b("_pq_.bar")],
        },
        M::NegotiateProtocolVersion {
            newest_minor: 0,
            unrecognized: vec![],
        },
        M::NoData,
        M::NotificationResponse {
            pid: 99,
            channel: b("chan"),
            payload: b("hello"),
        },
        M::ParameterDescription(vec![23, 25]),
        M::ParameterStatus {
            name: b("server_version"),
            value: b("20devel"),
        },
        M::ParseComplete,
        M::PortalSuspended,
        M::ReadyForQuery(TransactionStatus::Idle),
        M::ReadyForQuery(TransactionStatus::InBlock),
        M::ReadyForQuery(TransactionStatus::Failed),
        M::RowDescription(vec![
            FieldDescription {
                name: b("a"),
                table_oid: 16384,
                column: 1,
                type_oid: 23,
                type_size: 4,
                type_modifier: -1,
                format: 0,
            },
            FieldDescription {
                name: b("?column?"),
                table_oid: 0,
                column: 0,
                type_oid: 25,
                type_size: -1,
                type_modifier: -1,
                format: 1,
            },
        ]),
        M::RowDescription(vec![]),
    ]
}

fn startup_samples() -> Vec<Startup> {
    vec![
        Startup::Message {
            version: PROTOCOL_3_0,
            params: vec![(b("user"), b("alice")), (b("database"), b("db"))],
        },
        Startup::Message {
            version: PROTOCOL_3_2,
            params: vec![(b("user"), b("bob")), (b("_pq_.x"), vec![])],
        },
        Startup::Message {
            version: protocol(3, 9999),
            params: vec![],
        },
        Startup::SslRequest,
        Startup::GssEncRequest,
        Startup::Cancel {
            pid: 4242,
            key: vec![1, 2, 3, 4],
        },
        Startup::Cancel {
            pid: 4242,
            key: vec![5; 256],
        },
    ]
}

#[test]
fn frontend_round_trip() {
    for m in frontend_samples() {
        let mut buf = Vec::new();
        m.encode(&mut buf);
        // Length word matches.
        assert_eq!(
            u32::from_be_bytes(buf[1..5].try_into().unwrap()) as usize,
            buf.len() - 1
        );
        let mut r = &buf[..];
        assert_eq!(read_frontend(&mut r).unwrap(), m);
        assert!(r.is_empty());
        assert_eq!(FrontendMessage::decode(buf[0], &buf[5..]).unwrap(), m);
    }
}

#[test]
fn backend_round_trip() {
    for m in backend_samples() {
        let mut buf = Vec::new();
        m.write(&mut buf).unwrap();
        assert_eq!(
            u32::from_be_bytes(buf[1..5].try_into().unwrap()) as usize,
            buf.len() - 1
        );
        let mut r = &buf[..];
        assert_eq!(read_backend(&mut r).unwrap(), m, "{m:?}");
        assert!(r.is_empty());
    }
}

#[test]
fn startup_round_trip() {
    for s in startup_samples() {
        let mut buf = Vec::new();
        s.encode(&mut buf);
        let mut r = &buf[..];
        assert_eq!(read_startup(&mut r).unwrap(), s);
        assert!(r.is_empty());
    }
}

#[test]
fn stream_of_messages() {
    let mut buf = Vec::new();
    for m in frontend_samples() {
        m.write(&mut buf).unwrap();
    }
    let mut r = &buf[..];
    for m in frontend_samples() {
        assert_eq!(read_frontend(&mut r).unwrap(), m);
    }
    assert!(matches!(read_frontend(&mut r), Err(Error::Eof)));
}

#[test]
fn exact_bytes() {
    let mut buf = Vec::new();
    FrontendMessage::Query(b("select 1")).encode(&mut buf);
    assert_eq!(buf, b"Q\0\0\0\x0dselect 1\0");
    buf.clear();
    BackendMessage::ReadyForQuery(TransactionStatus::Idle).encode(&mut buf);
    assert_eq!(buf, b"Z\0\0\0\x05I");
    buf.clear();
    Startup::SslRequest.encode(&mut buf);
    assert_eq!(buf, [0, 0, 0, 8, 0x04, 0xd2, 0x16, 0x2f]);
    buf.clear();
    BackendMessage::Authentication(Authentication::Sasl(vec![b("SCRAM-SHA-256")])).encode(&mut buf);
    assert_eq!(buf, b"R\0\0\0\x17\0\0\0\x0aSCRAM-SHA-256\0\0");
    // Embedded NUL cuts the string, as C would.
    buf.clear();
    FrontendMessage::Query(b("a\0b")).encode(&mut buf);
    assert_eq!(buf, b"Q\0\0\0\x06a\0");
}

#[test]
fn auth_helpers() {
    assert_eq!(password(b"pw\0").unwrap(), b("pw"));
    assert_eq!(password(b"\0").unwrap(), b(""));
    for bad in [&b""[..], b"pw", b"p\0w\0"] {
        assert_eq!(
            password(bad).unwrap_err().message.id,
            "invalid password packet size"
        );
    }
    let s = SaslInitialResponse {
        mechanism: b("SCRAM-SHA-256"),
        data: Some(b("n,,")),
    };
    let FrontendMessage::AuthResponse(body) = s.to_message() else {
        panic!()
    };
    assert_eq!(SaslInitialResponse::decode(&body).unwrap(), s);
    assert!(SaslInitialResponse::decode(b"SCRAM\0\xff\xff\xff\xfe").is_err());
    assert!(SaslInitialResponse::decode(b"SCRAM\0\0\0\0\x01ab").is_err()); // trailing byte
}

fn msg_id(e: PgError) -> &'static str {
    e.message.id
}

#[test]
fn malformed_frontend_bodies() {
    let d = |tag: u8, body: &[u8]| msg_id(FrontendMessage::decode(tag, body).unwrap_err());
    assert_eq!(d(b'Q', b"select 1"), "invalid string in message");
    assert_eq!(d(b'Q', b"select 1\0x"), "invalid message format");
    assert_eq!(d(b'S', b"x"), "invalid message format");
    assert_eq!(d(b'H', b"x"), "invalid message format");
    assert_eq!(d(b'C', b""), "no data left in message");
    assert_eq!(d(b'C', b"X\0"), "invalid CLOSE message subtype %d");
    assert_eq!(d(b'D', b"X\0"), "invalid DESCRIBE message subtype %d");
    assert_eq!(d(b'D', b"S\0x"), "invalid message format"); // end check comes first
    assert_eq!(d(b'E', b"p\0\0\0"), "insufficient data left in message");
    assert_eq!(
        d(b'P', b"s\0q\0\0\x02\0\0\0\x17"),
        "insufficient data left in message"
    );
    // Bind with a parameter length of -2.
    assert_eq!(
        d(b'B', b"\0\0\0\0\0\x01\xff\xff\xff\xfe\0\0"),
        "insufficient data left in message"
    );
    // Bind claiming 5 bytes but giving 2.
    assert_eq!(
        d(b'B', b"\0\0\0\0\0\x01\0\0\0\x05ab"),
        "insufficient data left in message"
    );
    assert_eq!(
        d(b'F', b"\0\0\0\x01\0\0\0\x01\xff\xff\xff\xfe\0\0"),
        "invalid argument size %d in function call message"
    );
    assert_eq!(d(b'f', b"no nul"), "invalid string in message");
    assert_eq!(d(b'?', b""), "invalid frontend message type %d");
    // Upstream ignores bodies of CopyDone and Terminate.
    assert_eq!(
        FrontendMessage::decode(b'c', b"junk").unwrap(),
        FrontendMessage::CopyDone
    );
    assert_eq!(
        FrontendMessage::decode(b'X', b"junk").unwrap(),
        FrontendMessage::Terminate
    );

    let e = FrontendMessage::decode(b'C', b"X\0").unwrap_err();
    assert_eq!(e.severity, Severity::Error);
    assert_eq!(e.code, sqlstate::PROTOCOL_VIOLATION);
    assert_eq!(e.message.render(), "invalid CLOSE message subtype 88");
}

#[test]
fn malformed_backend_bodies() {
    let d = |tag: u8, body: &[u8]| BackendMessage::decode(tag, body).is_err();
    assert!(d(b'R', b"\0\0\0\x01")); // unknown auth code
    assert!(d(b'R', b"\0\0\0\x05\x01\x02")); // short MD5 salt
    assert!(d(b'R', b"\0\0\0\0x")); // trailing byte after AuthenticationOk
    assert!(d(b'R', b"\0\0\0\x0aSCRAM\0")); // SASL list without terminator
    assert!(d(b'K', b"\0\0\0\x01\x01\x02\x03")); // 3-byte key
    assert!(d(b'K', &[&[0u8, 0, 0, 1][..], &[0; 257]].concat()));
    assert!(d(b'Z', b"X"));
    assert!(d(b'Z', b""));
    assert!(d(b'D', b"\0\x01\0\0\0\x09ab"));
    assert!(d(b'E', b"SERROR\0")); // no terminator
    assert!(d(b'T', b"\0\x01a\0\0\0"));
    assert!(d(b'v', b"\0\0\0\x02\xff\xff\xff\xffa\0"));
    assert!(d(b'?', b""));
}

#[test]
fn framing_errors() {
    let comm = |bytes: &[u8]| match read_frontend(&mut &bytes[..]) {
        Err(Error::Comm(e)) => {
            assert_eq!(e.severity, Severity::Log);
            e.message.id
        }
        other => panic!("{other:?}"),
    };
    assert_eq!(comm(b"Q\0\0"), "unexpected EOF within message length word");
    assert_eq!(comm(b"Q\0\0\0\x03"), "invalid message length");
    assert_eq!(comm(b"Q\xff\xff\xff\xff"), "invalid message length");
    assert_eq!(comm(b"Q\0\0\0\x10abc"), "incomplete message from client");
    // Sync limit is small; Query limit is large.
    assert_eq!(comm(b"S\0\0\x27\x11"), "invalid message length");
    assert_eq!(comm(b"p\0\x01\0\0"), "invalid message length");
    assert!(
        matches!(read_frontend(&mut &b"Q\0\0\x27\x11"[..]), Err(Error::Comm(e)) if e.message.id == "incomplete message from client")
    );

    assert!(matches!(read_frontend(&mut &b""[..]), Err(Error::Eof)));
    match read_frontend(&mut &b"\x01\0\0\0\x04"[..]) {
        Err(Error::Report(e)) => {
            assert_eq!(e.severity, Severity::Fatal);
            assert_eq!(e.message.render(), "invalid frontend message type 1");
        }
        other => panic!("{other:?}"),
    }
    // A bad body is reported but the stream stays in sync.
    let mut r = &b"Q\0\0\0\x05xS\0\0\0\x04"[..];
    assert!(
        matches!(read_frontend(&mut r), Err(Error::Report(e)) if e.severity == Severity::Error)
    );
    assert_eq!(read_frontend(&mut r).unwrap(), FrontendMessage::Sync);
}

#[test]
fn startup_errors() {
    let id = |bytes: &[u8]| match read_startup(&mut &bytes[..]) {
        Err(Error::Comm(e) | Error::Report(e)) => e.message.id,
        other => panic!("{other:?}"),
    };
    assert!(matches!(read_startup(&mut &b""[..]), Err(Error::Eof)));
    assert_eq!(id(b"\0\0"), "incomplete startup packet");
    assert_eq!(id(b"\0\0\0\x07\0\0\0"), "invalid length of startup packet");
    assert_eq!(id(b"\0\0\x27\x15"), "invalid length of startup packet"); // 10005
    assert_eq!(id(b"\0\0\0\x10\0\x03\0\0"), "incomplete startup packet");
    // A TLS ClientHello (direct SSL) looks like a huge length.
    assert_eq!(
        id(b"\x16\x03\x01\x02\0"),
        "invalid length of startup packet"
    );

    let cancel = |key_len: usize| {
        let mut p = vec![];
        p.extend(CANCEL_REQUEST_CODE.to_be_bytes());
        p.extend(7i32.to_be_bytes());
        p.extend(vec![1; key_len]);
        msg_id_of(Startup::decode(&p))
    };
    assert_eq!(
        cancel(0),
        "invalid length of cancel key in cancel request packet"
    );
    assert_eq!(
        cancel(257),
        "invalid length of cancel key in cancel request packet"
    );
    assert_eq!(
        msg_id_of(Startup::decode(&[0x04, 0xd2, 0x16, 0x2e, 0, 0])),
        "invalid length of cancel request packet"
    );
    assert_eq!(
        msg_id_of(Startup::decode(&[0, 3])),
        "invalid length of startup packet"
    );

    let layout = "invalid startup packet layout: expected terminator as last byte";
    let v3 = |rest: &[u8]| [&[0u8, 3, 0, 0][..], rest].concat();
    assert_eq!(msg_id_of(Startup::decode(&v3(b""))), layout);
    assert_eq!(msg_id_of(Startup::decode(&v3(b"user\0bob\0"))), layout); // no final NUL
    assert_eq!(msg_id_of(Startup::decode(&v3(b"user\0"))), layout); // missing value
    assert_eq!(msg_id_of(Startup::decode(&v3(b"user\0bob\0\0x"))), layout); // junk after
    assert_eq!(msg_id_of(Startup::decode(&v3(b"user\0bob"))), layout);
    assert!(Startup::decode(&v3(b"user\0bob\0\0")).is_ok());
    assert_eq!(
        Startup::decode(&v3(b"\0")).unwrap(),
        Startup::Message {
            version: PROTOCOL_3_0,
            params: vec![]
        }
    );
    match Startup::decode(&v3(b"")) {
        Err(Error::Report(e)) => assert_eq!(e.severity, Severity::Fatal),
        other => panic!("{other:?}"),
    }
    // Other major versions: params left unparsed, version check reports.
    let v2 = Startup::decode(&[0, 2, 0, 0, b'x']).unwrap();
    assert_eq!(
        v2,
        Startup::Message {
            version: protocol(2, 0),
            params: vec![]
        }
    );
    let e = check_protocol_version(protocol(2, 0)).unwrap_err();
    assert_eq!(
        e.message.render(),
        "unsupported frontend protocol 2.0: server supports 3.0 to 3.2"
    );
    assert_eq!(e.code, sqlstate::FEATURE_NOT_SUPPORTED);
    assert!(check_protocol_version(PROTOCOL_3_0).is_ok());
    assert!(check_protocol_version(protocol(3, 9999)).is_ok());
}

fn msg_id_of(r: Result<Startup, Error>) -> &'static str {
    match r {
        Err(Error::Comm(e) | Error::Report(e)) => e.message.id,
        other => panic!("{other:?}"),
    }
}

#[test]
fn error_response_fields() {
    let mut e = error!(
        sqlstate::UNDEFINED_COLUMN,
        "column \"%s\" does not exist", "foo"
    )
    .hint(
        "Perhaps you meant to reference the column \"%s\".",
        args!["t.fo"],
    )
    .detail("detail %d", args![1])
    .position(8);
    e.context = Some(errors::Msg {
        id: "SQL function \"%s\"",
        args: args!["f"],
    });
    e.schema = Some("public".into());
    e.table = Some("t".into());
    e.column = Some("foo".into());
    e.datatype = Some("int4".into());
    e.constraint = Some("t_pkey".into());
    e.location = None; // (the test's own file and line)
    let BackendMessage::ErrorResponse(f) = BackendMessage::from_error(&e) else {
        panic!()
    };
    let f: Vec<(char, String)> = f
        .into_iter()
        .map(|(k, v)| (k as char, String::from_utf8(v).unwrap()))
        .collect();
    let want = [
        ('S', "ERROR"),
        ('V', "ERROR"),
        ('C', "42703"),
        ('M', "column \"foo\" does not exist"),
        ('D', "detail 1"),
        ('H', "Perhaps you meant to reference the column \"t.fo\"."),
        ('W', "SQL function \"f\""),
        ('s', "public"),
        ('t', "t"),
        ('c', "foo"),
        ('d', "int4"),
        ('n', "t_pkey"),
        ('P', "8"),
    ];
    let mut want: Vec<(char, String)> = want.map(|(k, v)| (k, v.to_string())).to_vec();
    // the stable message ID (ferrogres extension, see DEVIATIONS.md)
    want.push(('I', errors::message_id(e.message.id)));
    assert_eq!(f, want);

    let mut n = report!(Notice, sqlstate::SUCCESSFUL_COMPLETION, "hello");
    n.location = None;
    let m = BackendMessage::from_error(&n);
    let mut buf = Vec::new();
    m.encode(&mut buf);
    let id = errors::message_id("hello");
    let want = format!("N\0\0\0\x35SNOTICE\0VNOTICE\0C00000\0Mhello\0I{id}\0\0");
    assert_eq!(buf, want.as_bytes());
    assert!(matches!(
        BackendMessage::from_error(&report!(Fatal, sqlstate::ADMIN_SHUTDOWN, "x")),
        BackendMessage::ErrorResponse(_)
    ));
    assert!(matches!(
        BackendMessage::from_error(&report!(Warning, sqlstate::WARNING, "x")),
        BackendMessage::NoticeResponse(_)
    ));

    let mut v2 = Vec::new();
    encode_error_v2(
        &check_protocol_version(protocol(2, 0)).unwrap_err(),
        &mut v2,
    );
    assert_eq!(
        v2,
        b"EFATAL:  unsupported frontend protocol 2.0: server supports 3.0 to 3.2\n\0"
    );
}

/// Truncations, mutations and random bytes never panic, and a stream of
/// them always ends (deterministic stand-in for a fuzzer: no cargo-fuzz
/// here, and the crate is safe Rust). Covers the pre-auth trust boundary:
/// startup packets, SSL/GSS/cancel requests, password and SASL messages.
#[test]
fn garbage_never_panics() {
    let mut seed = 0x9e37_79b9_7f4a_7c15u64;
    let mut rand = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    let mut inputs: Vec<Vec<u8>> = Vec::new();
    for m in frontend_samples() {
        let mut b = Vec::new();
        m.encode(&mut b);
        inputs.push(b);
    }
    for m in backend_samples() {
        let mut b = Vec::new();
        m.encode(&mut b);
        inputs.push(b);
    }
    for s in startup_samples() {
        let mut b = Vec::new();
        s.encode(&mut b);
        inputs.push(b);
    }
    for (mech, data) in [
        (&b"SCRAM-SHA-256"[..], Some(&b"n,,n=,r=abcdef"[..])),
        (b"SCRAM-SHA-256-PLUS", None),
    ] {
        let mut b = Vec::new();
        SaslInitialResponse {
            mechanism: mech.to_vec(),
            data: data.map(<[u8]>::to_vec),
        }
        .to_message()
        .encode(&mut b);
        inputs.push(b);
    }
    for _ in 0..200 {
        inputs.push((0..rand() % 64).map(|_| rand() as u8).collect());
    }
    // A startup packet, then the messages a client sends before
    // ReadyForQuery, as one stream.
    let mut stream = Vec::new();
    startup_samples()[0].encode(&mut stream);
    FrontendMessage::password(b"secret").encode(&mut stream);
    FrontendMessage::Query(b("select 1")).encode(&mut stream);
    inputs.push(stream);
    let poke = |bytes: &[u8]| {
        let _ = read_backend(&mut &bytes[..]);
        if let Some((&tag, body)) = bytes.split_first() {
            let _ = FrontendMessage::decode(tag, body);
            let _ = BackendMessage::decode(tag, body);
        }
        let _ = Startup::decode(bytes);
        let _ = password(bytes);
        let _ = SaslInitialResponse::decode(bytes);
        let _ = check_protocol_version(bytes.iter().fold(0, |a, &x| a << 8 | u32::from(x)));
        // As a connection reads: startup packets until a StartupMessage,
        // then frontend messages until an error; each read consumes bytes.
        let mut r = bytes;
        loop {
            let before = r.len();
            match read_startup(&mut r) {
                Ok(Startup::Message { .. }) => break,
                Ok(_) => assert!(r.len() < before),
                Err(_) => return,
            }
        }
        loop {
            let before = r.len();
            match read_frontend(&mut r) {
                Ok(_) => assert!(r.len() < before),
                Err(_) => return,
            }
        }
    };
    for input in &inputs {
        for n in 0..=input.len() {
            poke(&input[..n]);
        }
        for _ in 0..300 {
            let mut x = input.clone();
            // 1-4 mutations: byte flip, insert, delete, length-word smash,
            // splice from another input.
            for _ in 0..1 + rand() % 4 {
                let i = if x.is_empty() {
                    0
                } else {
                    rand() as usize % x.len()
                };
                match rand() % 5 {
                    0 if !x.is_empty() => x[i] = rand() as u8,
                    1 => x.insert(i, rand() as u8),
                    2 if !x.is_empty() => {
                        x.remove(i);
                    }
                    3 if x.len() >= i + 4 => {
                        let v = [0, 4, 0x7fff_ffff, u32::MAX, rand() as u32][rand() as usize % 5];
                        x[i..i + 4].copy_from_slice(&v.to_be_bytes());
                    }
                    _ => {
                        let other = &inputs[rand() as usize % inputs.len()];
                        let at = rand() as usize % (other.len() + 1);
                        x.splice(i..i, other[at..].iter().copied());
                    }
                }
            }
            poke(&x);
            if x.len() > 5 {
                poke(&x[5..]);
            }
        }
    }
}
