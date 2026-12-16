//! Expected texts come from a stock server built with libxml2 2.9.13.

use super::*;

fn detail(s: &str, opt: XmlOption) -> String {
    let mut w = Vec::new();
    let e = parse(s, opt, true, &mut w).expect_err("should fail");
    match &e.detail {
        Some(m) => m.render(),
        None => String::new(),
    }
}

fn warn(s: &str, opt: XmlOption) -> Vec<String> {
    let mut w = Vec::new();
    parse(s, opt, true, &mut w).expect("should parse");
    w.iter().map(|e| e.message.render()).collect()
}

const C: XmlOption = XmlOption::Content;
const D: XmlOption = XmlOption::Document;

#[test]
fn errors() {
    assert_eq!(
        detail("<value>three</wrong>  ", C),
        "line 1: Opening and ending tag mismatch: value line 1 and wrong\n<value>three</wrong>  \n                    ^"
    );
    assert_eq!(
        detail("<a><b x=1/></a>", C),
        "line 1: AttValue: \" or ' expected\n<a><b x=1/></a>\n        ^\n\
         line 1: attributes construct error\n<a><b x=1/></a>\n        ^\n\
         line 1: Couldn't find end of Start Tag b line 1\n<a><b x=1/></a>\n        ^"
    );
    assert_eq!(
        detail("<a>", C),
        "line 1: Premature end of data in tag a line 1\n<a>\n   ^"
    );
    assert_eq!(
        detail("<a b=\"1\" b=\"2\"/>", C),
        "line 1: Attribute b redefined\n<a b=\"1\" b=\"2\"/>\n              ^"
    );
    assert_eq!(
        detail("</a>", C),
        "line 1: chunk is not well balanced\n</a>\n^"
    );
    assert_eq!(
        detail("<a>]]></a>", C),
        "line 1: Sequence ']]>' not allowed in content\n<a>]]></a>\n   ^"
    );
    assert_eq!(
        detail("<a>&#xZ;</a>", C),
        "line 1: CharRef: invalid hexadecimal value\n<a>&#xZ;</a>\n      ^\n\
         line 1: xmlParseCharRef: invalid xmlChar value 0\n<a>&#xZ;</a>\n      ^"
    );
    assert_eq!(
        detail("<?XML x?>", C),
        "line 1: Invalid PI name\n<?XML x?>\n     ^"
    );
    assert_eq!(
        detail("<a><!-- a -- b --></a>", C),
        "line 1: Double hyphen within comment: <!-- a \n<a><!-- a -- b --></a>\n          ^"
    );
    assert_eq!(
        detail("<a><![CDATA[abcd</a>", C),
        "line 1: CData section not finished\nabcd</\n<a><![CDATA[abcd</a>\n                    ^\n\
         line 1: Premature end of data in tag a line 1\n<a><![CDATA[abcd</a>\n                    ^"
    );
    assert_eq!(
        detail("", D),
        "line 1: switching encoding : no input\n\n^\nline 1: Document is empty\n\n^"
    );
    assert_eq!(
        detail("<?xml version=\"1.0\"?><?xml version=\"1.0\"?>", C),
        "line 1: XML declaration allowed only at the start of the document\n<?xml version=\"1.0\"?>\n     ^"
    );
    assert_eq!(
        detail("<undefinedentity>&idontexist;</undefinedentity>", C),
        "line 1: Entity 'idontexist' not defined\n<undefinedentity>&idontexist;</undefinedentity>\n                             ^"
    );
}

#[test]
fn warnings() {
    assert_eq!(
        warn("<?xmlfoo x?>", C),
        ["line 1: xmlParsePITarget: invalid name prefix 'xml'\n<?xmlfoo x?>\n        ^"]
    );
    assert!(warn("<a:b:c/>", C).is_empty());
    assert!(warn("<invalidns xmlns='&lt;'/>", C).is_empty());
}

fn ser(s: &str, opt: XmlOption) -> String {
    serialize(s, opt, true, &mut Vec::new()).unwrap()
}

#[test]
fn indent() {
    assert_eq!(
        ser(
            "<foo><bar><val x=\"y\">42</val><val x=\"y\">text node<val>73</val></val></bar></foo>",
            D
        ),
        "<foo>\n  <bar>\n    <val x=\"y\">42</val>\n    <val x=\"y\">text node<val>73</val></val>\n  </bar>\n</foo>"
    );
    assert_eq!(ser("<!DOCTYPE a><a/>", C), "<!DOCTYPE a>\n<a/>\n");
    assert_eq!(
        ser("<foo>   <bar></bar>    </foo>", D),
        "<foo>\n  <bar/>\n</foo>"
    );
    assert_eq!(
        ser("text node<foo>    <bar></bar>   </foo>", C),
        "text node\n<foo>\n  <bar/>\n</foo>"
    );
    assert_eq!(ser("  ", C), "  ");
    assert_eq!(
        ser(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?><foo><bar><val>73</val></bar></foo>",
            D
        ),
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<foo>\n  <bar>\n    <val>73</val>\n  </bar>\n</foo>"
    );
    assert_eq!(
        ser("<foo a=\"é\">é\r\nx</foo>", C),
        "<foo a=\"é\">&#xE9;\nx</foo>"
    );
    assert!(serialize("", D, true, &mut Vec::new()).is_err());
}

#[test]
fn helpers() {
    assert_eq!(
        element("foo", &[("a", Some("é<>\"&\n\t\r"))], &["é".into()]),
        "<foo a=\"&#xE9;&lt;&gt;&quot;&amp;&#10;&#9;&#13;\">é</foo>"
    );
    assert_eq!(element("foo", &[], &[String::new()]), "<foo></foo>");
    assert_eq!(element("foo", &[], &[]), "<foo/>");
    assert_eq!(
        map_sql_identifier_to_xml_name("foo bar", false, false),
        "foo_x0020_bar"
    );
    assert_eq!(
        map_sql_identifier_to_xml_name(":one:", true, false),
        "_x003A_one_x003A_"
    );
    assert_eq!(map_xml_name_to_sql_identifier("foo_x0020_bar"), "foo bar");
    assert_eq!(
        concat(&[
            "<?xml version=\"1.1\"?><foo/>",
            "<?xml version=\"1.1\" standalone=\"no\"?><bar/>"
        ]),
        "<?xml version=\"1.1\"?><foo/><bar/>"
    );
    assert_eq!(
        root("<foo/>", None, 0),
        "<?xml version=\"1.0\" standalone=\"yes\"?><foo/>"
    );
    assert_eq!(out("<?xml version=\"1.0\"?>\n<foo/>"), "<foo/>");
    assert_eq!(base64(b"abcd"), "YWJjZA==");
    assert_eq!(binhex(&[0xab, 1]), "AB01");
}

/// fuzz: the line number of each error and element used to be counted from
/// the start of the input (quadratic in errors/elements).
#[test]
fn many_errors_and_elements_are_linear() {
    let t = std::time::Instant::now();
    let s = format!("<r>{}</r>", "&e;".repeat(40_000));
    assert!(parse(&s, C, true, &mut Vec::new()).is_err());
    let s = format!("<r>{}</r>", "<a/>".repeat(100_000));
    assert!(parse(&s, C, true, &mut Vec::new()).is_ok());
    assert!(t.elapsed().as_secs() < 5, "{:?}", t.elapsed());
    // the cached line count stays right across lines
    assert_eq!(
        detail("<a>\n&x;\n</b>\n", C),
        "line 2: Entity 'x' not defined\n&x;\n   ^\n\
line 3: Opening and ending tag mismatch: a line 1 and b\n</b>\n    ^"
    );
}

/// fuzz: a looping entity with several self-references in an attribute value
/// took exponential time to give up.
#[test]
fn attr_entity_loop_is_fast() {
    let t = std::time::Instant::now();
    let s = "<!DOCTYPE r [<!ENTITY b \"&b;&b;&b;&b;&b;&b;&b;&b;\">]><r a=\"&b;\"/>";
    assert!(parse(s, D, true, &mut Vec::new()).is_err());
    assert!(t.elapsed().as_secs() < 2, "{:?}", t.elapsed());
}
