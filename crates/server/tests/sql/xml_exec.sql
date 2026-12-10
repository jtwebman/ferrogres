-- P1-355a: the xml type and SQL/XML functions (a server built with
-- --features xml). Upstream xml.sql minus its XPath/XMLTABLE parts, with a
-- small emp table; then probes of libxml's error texts, DTDs, INDENT and
-- view deparsing.
CREATE TABLE emp (name text, age int4, salary int4);
INSERT INTO emp VALUES ('sharon', 25, 1000), ('sam', 30, 2000), ('bill', 20, 1000);
CREATE TABLE xmltest (
    id int,
    data xml
);

INSERT INTO xmltest VALUES (1, '<value>one</value>');
INSERT INTO xmltest VALUES (2, '<value>two</value>');
INSERT INTO xmltest VALUES (3, '<value>three</wrong>  ');

-- If no XML data could be inserted, skip the tests as the server has been
-- compiled without libxml support.

SELECT * FROM xmltest;

-- test non-throwing API, too
SELECT pg_input_is_valid('<value>one</value>', 'xml');
SELECT pg_input_is_valid('<value>one</', 'xml');
SELECT message FROM pg_input_error_info('<value>one</', 'xml');
SELECT pg_input_is_valid('<?xml version="1.0" standalone="y"?><foo/>', 'xml');
SELECT message FROM pg_input_error_info('<?xml version="1.0" standalone="y"?><foo/>', 'xml');


SELECT xmlcomment('test');
SELECT xmlcomment('-test');
SELECT xmlcomment('test-');
SELECT xmlcomment('--test');
SELECT xmlcomment('te st');


SELECT xmlconcat(xmlcomment('hello'),
                 xmlelement(NAME qux, 'foo'),
                 xmlcomment('world'));

SELECT xmlconcat('hello', 'you');
SELECT xmlconcat(1, 2);
SELECT xmlconcat('bad', '<wrong></syntax>  ');
SELECT xmlconcat('<foo/>', NULL, '<?xml version="1.1" standalone="no"?><bar/>');
SELECT xmlconcat('<?xml version="1.1"?><foo/>', NULL, '<?xml version="1.1" standalone="no"?><bar/>');
SELECT xmlconcat(NULL);
SELECT xmlconcat(NULL, NULL);


SELECT xmlelement(name element,
                  xmlattributes (1 as one, 'deuce' as two),
                  'content');

SELECT xmlelement(name element,
                  xmlattributes ('unnamed and wrong'));

SELECT xmlelement(name element, xmlelement(name nested, 'stuff'));

SELECT xmlelement(name employee, xmlforest(name, age, salary as pay)) FROM emp;

SELECT xmlelement(name duplicate, xmlattributes(1 as a, 2 as b, 3 as a));

SELECT xmlelement(name num, 37);
SELECT xmlelement(name foo, text 'bar');
SELECT xmlelement(name foo, xml 'bar');
SELECT xmlelement(name foo, text 'b<a/>r');
SELECT xmlelement(name foo, xml 'b<a/>r');
SELECT xmlelement(name foo, array[1, 2, 3]);
SET xmlbinary TO base64;
SELECT xmlelement(name foo, bytea 'bar');
SET xmlbinary TO hex;
SELECT xmlelement(name foo, bytea 'bar');

SELECT xmlelement(name foo, xmlattributes(true as bar));
SELECT xmlelement(name foo, xmlattributes('2009-04-09 00:24:37'::timestamp as bar));
SELECT xmlelement(name foo, xmlattributes('infinity'::timestamp as bar));
SELECT xmlelement(name foo, xmlattributes('<>&"''' as funny, xml 'b<a/>r' as funnier));


SELECT xmlparse(content '');
SELECT xmlparse(content '  ');
SELECT xmlparse(content 'abc');
SELECT xmlparse(content '<abc>x</abc>');
SELECT xmlparse(content '<invalidentity>&</invalidentity>');
SELECT xmlparse(content '<undefinedentity>&idontexist;</undefinedentity>');
SELECT xmlparse(content '<invalidns xmlns=''&lt;''/>');
SELECT xmlparse(content '<relativens xmlns=''relative''/>');
SELECT xmlparse(content '<twoerrors>&idontexist;</unbalanced>  ');
SELECT xmlparse(content '<nosuchprefix:tag/>');

SELECT xmlparse(document '!');
SELECT xmlparse(document 'abc');
SELECT xmlparse(document '<abc>x</abc>');
SELECT xmlparse(document '<invalidentity>&</abc>  ');
SELECT xmlparse(document '<undefinedentity>&idontexist;</abc>  ');
SELECT xmlparse(document '<invalidns xmlns=''&lt;''/>');
SELECT xmlparse(document '<relativens xmlns=''relative''/>');
SELECT xmlparse(document '<twoerrors>&idontexist;</unbalanced>  ');
SELECT xmlparse(document '<nosuchprefix:tag/>');


SELECT xmlpi(name foo);
SELECT xmlpi(name xml);
SELECT xmlpi(name xmlstuff);
SELECT xmlpi(name foo, 'bar');
SELECT xmlpi(name foo, 'in?>valid');
SELECT xmlpi(name foo, null);
SELECT xmlpi(name xml, null);
SELECT xmlpi(name xmlstuff, null);
SELECT xmlpi(name "xml-stylesheet", 'href="mystyle.css" type="text/css"');
SELECT xmlpi(name foo, '   bar');


SELECT xmlroot(xml '<foo/>', version no value, standalone no value);
SELECT xmlroot(xml '<foo/>', version '2.0');
SELECT xmlroot(xml '<foo/>', version no value, standalone yes);
SELECT xmlroot(xml '<?xml version="1.1"?><foo/>', version no value, standalone yes);
SELECT xmlroot(xmlroot(xml '<foo/>', version '1.0'), version '1.1', standalone no);
SELECT xmlroot('<?xml version="1.1" standalone="yes"?><foo/>', version no value, standalone no);
SELECT xmlroot('<?xml version="1.1" standalone="yes"?><foo/>', version no value, standalone no value);
SELECT xmlroot('<?xml version="1.1" standalone="yes"?><foo/>', version no value);


SELECT xmlroot (
  xmlelement (
    name gazonk,
    xmlattributes (
      'val' AS name,
      1 + 1 AS num
    ),
    xmlelement (
      NAME qux,
      'foo'
    )
  ),
  version '1.0',
  standalone yes
);


SELECT xmlserialize(content data as character varying(20)) FROM xmltest;
SELECT xmlserialize(content 'good' as char(10));
SELECT xmlserialize(document 'bad' as text);

-- indent
SELECT xmlserialize(DOCUMENT '<foo><bar><val x="y">42</val></bar></foo>' AS text INDENT);
SELECT xmlserialize(CONTENT  '<foo><bar><val x="y">42</val></bar></foo>' AS text INDENT);
-- no indent
SELECT xmlserialize(DOCUMENT '<foo><bar><val x="y">42</val></bar></foo>' AS text NO INDENT);
SELECT xmlserialize(CONTENT  '<foo><bar><val x="y">42</val></bar></foo>' AS text NO INDENT);
-- indent non singly-rooted xml
SELECT xmlserialize(DOCUMENT '<foo>73</foo><bar><val x="y">42</val></bar>' AS text INDENT);
SELECT xmlserialize(CONTENT  '<foo>73</foo><bar><val x="y">42</val></bar>' AS text INDENT);
-- indent non singly-rooted xml with mixed contents
SELECT xmlserialize(DOCUMENT 'text node<foo>73</foo>text node<bar><val x="y">42</val></bar>' AS text INDENT);
SELECT xmlserialize(CONTENT  'text node<foo>73</foo>text node<bar><val x="y">42</val></bar>' AS text INDENT);
-- indent singly-rooted xml with mixed contents
SELECT xmlserialize(DOCUMENT '<foo><bar><val x="y">42</val><val x="y">text node<val>73</val></val></bar></foo>' AS text INDENT);
SELECT xmlserialize(CONTENT  '<foo><bar><val x="y">42</val><val x="y">text node<val>73</val></val></bar></foo>' AS text INDENT);
-- indent empty string
SELECT xmlserialize(DOCUMENT '' AS text INDENT);
SELECT xmlserialize(CONTENT  '' AS text INDENT);
-- whitespaces
SELECT xmlserialize(DOCUMENT '  ' AS text INDENT);
SELECT xmlserialize(CONTENT  '  ' AS text INDENT);
-- indent null
SELECT xmlserialize(DOCUMENT NULL AS text INDENT);
SELECT xmlserialize(CONTENT  NULL AS text INDENT);
-- indent with XML declaration
SELECT xmlserialize(DOCUMENT '<?xml version="1.0" encoding="UTF-8"?><foo><bar><val>73</val></bar></foo>' AS text INDENT);
SELECT xmlserialize(CONTENT  '<?xml version="1.0" encoding="UTF-8"?><foo><bar><val>73</val></bar></foo>' AS text INDENT);
-- indent containing DOCTYPE declaration
SELECT xmlserialize(DOCUMENT '<!DOCTYPE a><a/>' AS text INDENT);
SELECT xmlserialize(CONTENT  '<!DOCTYPE a><a/>' AS text INDENT);
-- indent xml with empty element
SELECT xmlserialize(DOCUMENT '<foo><bar></bar></foo>' AS text INDENT);
SELECT xmlserialize(CONTENT  '<foo><bar></bar></foo>' AS text INDENT);
-- 'no indent' = not using 'no indent'
SELECT xmlserialize(DOCUMENT '<foo><bar><val x="y">42</val></bar></foo>' AS text) = xmlserialize(DOCUMENT '<foo><bar><val x="y">42</val></bar></foo>' AS text NO INDENT);
SELECT xmlserialize(CONTENT  '<foo><bar><val x="y">42</val></bar></foo>' AS text) = xmlserialize(CONTENT '<foo><bar><val x="y">42</val></bar></foo>' AS text NO INDENT);
-- indent xml strings containing blank nodes
SELECT xmlserialize(DOCUMENT '<foo>   <bar></bar>    </foo>' AS text INDENT);
SELECT xmlserialize(CONTENT  'text node<foo>    <bar></bar>   </foo>' AS text INDENT);

SELECT xml '<foo>bar</foo>' IS DOCUMENT;
SELECT xml '<foo>bar</foo><bar>foo</bar>' IS DOCUMENT;
SELECT xml '<abc/>' IS NOT DOCUMENT;
SELECT xml 'abc' IS NOT DOCUMENT;
SELECT '<>' IS NOT DOCUMENT;


SELECT xmlagg(data) FROM xmltest;
SELECT xmlagg(data) FROM xmltest WHERE id > 10;
SELECT xmlelement(name employees, xmlagg(xmlelement(name name, name))) FROM emp;


-- Check mapping SQL identifier to XML name

SELECT xmlpi(name ":::_xml_abc135.%-&_");
SELECT xmlpi(name "123");


PREPARE foo (xml) AS SELECT xmlconcat('<foo/>', $1);

SET XML OPTION DOCUMENT;
EXECUTE foo ('<bar/>');
EXECUTE foo ('bad');
SELECT xml '<!DOCTYPE a><a/><b/>';

SET XML OPTION CONTENT;
EXECUTE foo ('<bar/>');
EXECUTE foo ('good');
SELECT xml '<!-- in SQL:2006+ a doc is content too--> <?y z?> <!DOCTYPE a><a/>';
SELECT xml '<?xml version="1.0"?> <!-- hi--> <!DOCTYPE a><a/>';
SELECT xml '<!DOCTYPE a><a/>';
SELECT xml '<!-- hi--> oops <!DOCTYPE a><a/>';
SELECT xml '<!-- hi--> <oops/> <!DOCTYPE a><a/>';
SELECT xml '<!DOCTYPE a><a/><b/>';


-- Test backwards parsing

CREATE VIEW xmlview1 AS SELECT xmlcomment('test');
CREATE VIEW xmlview2 AS SELECT xmlconcat('hello', 'you');
CREATE VIEW xmlview3 AS SELECT xmlelement(name element, xmlattributes (1 as ":one:", 'deuce' as two), 'content&');
CREATE VIEW xmlview4 AS SELECT xmlelement(name employee, xmlforest(name, age, salary as pay)) FROM emp;
CREATE VIEW xmlview5 AS SELECT xmlparse(content '<abc>x</abc>');
CREATE VIEW xmlview6 AS SELECT xmlpi(name foo, 'bar');
CREATE VIEW xmlview7 AS SELECT xmlroot(xml '<foo/>', version no value, standalone yes);
CREATE VIEW xmlview8 AS SELECT xmlserialize(content 'good' as char(10));
CREATE VIEW xmlview9 AS SELECT xmlserialize(content 'good' as text);
CREATE VIEW xmlview10 AS SELECT xmlserialize(document '<foo><bar>42</bar></foo>' AS text indent);
CREATE VIEW xmlview11 AS SELECT xmlserialize(document '<foo><bar>42</bar></foo>' AS character varying no indent);

SELECT table_name, view_definition FROM information_schema.views
  WHERE table_name LIKE 'xmlview%' ORDER BY 1;

select '<a><b x=1/></a>'::xml;
select '<a>'::xml;
select '<a b="1" b="2"/>'::xml;
select '<a></a'::xml;
select '<!-- x'::xml;
select '<?xml version="1.0"?><?xml version="1.0"?>'::xml;
select '<a>]]></a>'::xml;
select '&#0;'::xml;
select '<a x="<"/>'::xml;
select '<a:b:c/>'::xml;
select '</a>'::xml;
select '<a>&#xZ;</a>'::xml;
select '<?xmlfoo x?>'::xml;
select '<?XML x?>'::xml;
select '<a><!-- é -- b --></a>'::xml;
select '<a><!-- a -- b --></a>'::xml;
select '<a><![CDATA[abcd</a>'::xml;
select xmlparse(document '<?xml version="1.0" standalone="y"?><a/>');
select xmlparse(document '<?xml version="2.0"?><a/>');
-- (version 1.1 WARNING left out: in the extended protocol it comes at Parse here, at Bind in stock, which plans there)
select xmlparse(document '');
select xmlparse(document '<a/><b/>');
select xmlparse(document 'abc');
select xmlparse(document '<a>x</a>  y');
select xmlparse(content '<a>&amp;&lt;&#65;&#x42;</a>');
select xmlparse(content E'<a>\n<b/>\n</c>');
select xmlparse(content E'line1\nline2 <a>\n  <b></a>');
select xmlparse(document '<!DOCTYPE a [<!ENTITY e "x<b>y</b>">]><a>&e;</a>');
select xmlparse(document '<!DOCTYPE a [<!ENTITY e "x<b>y">]><a>&e;</a>');
select xmlparse(document '<!DOCTYPE a [<!ENTITY e "x">]><a b="&e;"/>');
select xmlparse(document '<!DOCTYPE a [<!ELEMENT a ANY><!ATTLIST a b CDATA "d">]><a/>');
select xmlserialize(document '<!DOCTYPE a [<!ENTITY e "x&amp;y"><!ELEMENT a ANY>]><a>&e;</a>' as text indent);
select xmlserialize(content '<a xmlns="u" xmlns:p="v" p:x="1"><p:b/><!-- c --><?pi d?></a><b>t<c/></b>' as text indent);
select xmlserialize(document E'<a>\n  <b>  </b>\n  <c xml:space="preserve">  <d/>  </c>\n</a>' as text indent);
select xmlelement(name "a:b", xmlattributes('x' as "c d"), 'y');
select xmlforest('a' as "1x", 2 as "xmlfoo", null as z);
select xmlpi(name foo, '  bar baz');
select xmlpi(name xml);
select xmlpi(name foo, 'a?>b');
select xmlroot(xmlparse(document '<?xml version="1.0" standalone="no"?><a/>'), version '1.1');
select xmlconcat('<?xml version="1.0" standalone="yes"?><a/>', '<?xml version="1.0" standalone="yes"?><b/>');
select xmlelement(name foo, '2009-04-09 00:24:37'::timestamptz, 'infinity'::date);
select xmlelement(name foo, 'infinity'::timestamp);
select xml_is_well_formed('<a/>'), xml_is_well_formed_document('<a/><b/>'), xml_is_well_formed_content('<a/><b/>');
select xmltext(E'a<b>&"c\r');
select xmlagg(x) from (values ('<a/>'::xml), (null), ('<b/>')) v(x);
select '<a/>'::xml::text, 'x'::text::xml, '<a/>'::varchar::xml;
select xmlelement(name foo, bytea '\x00ff' || repeat('x', 60)::bytea);
set xmloption = document;
select 'abc'::xml;
select '<a/>'::xml;
reset xmloption;
select xmlparse(content '<invalidns xmlns=''&lt;''/>');
select xmlparse(content '<a xmlns:p=""/>');
select xmlparse(content '<p:a/>');
select xmlserialize(content '<?xml version="1.0" standalone="yes"?><a/>' as text indent);
select xmlserialize(document '<?xml version="1.0" standalone="yes"?><a>é&#13;</a>' as text indent);
select xmlparse(content '<a>x</a><!-- c --> <?p?> text');
select xml '<?xml version="1.1"?>
<a/>', xml '<?xml version="1.0"?>
<a/>';

select xmlparse(document '<!DOCTYPE a [<!ENTITY e "&f;"><!ENTITY f "&e;">]><a>&e;</a>');
select xmlparse(document '<!DOCTYPE a [<!ENTITY e "a&b">]><a/>');
select xmlparse(document '<!DOCTYPE a [<!ENTITY e "x"]><a/>');
select xmlparse(document '<!DOCTYPE a SYSTEM "http://x/y.dtd"><a>&nbsp;</a>');
select xmlparse(content 'é<a>ü</b>');
select xmlparse(content E'<a>\t<b x="1\ty"/>\r\n</c>');
select xmlparse(content '<a>' || repeat('x', 100) || '</b>');
select xmlparse(content repeat('y', 100) || '<a></b>');
select xmlparse(content '<a b=''x''c="y"/>');
select xmlparse(content '<a b/>');
select xmlparse(content '<a =""/>');
select xmlparse(content '<1a/>');
select xmlparse(content '<a></a b>');
select xmlparse(content '<a>&;</a>');
select xmlparse(content '<a>&amp</a>');
select xmlparse(content '<a>&#1114112;</a>');
select xmlparse(content '<a>&#xD800;</a>');
select xmlparse(content '<a><?pi?></a><?pi x?>');
select xmlparse(content '<a><![CDATA[x]]]]><![CDATA[>]]></a>');
select xmlserialize(content '<a><![CDATA[x]]]]><![CDATA[>y]]></a>' as text indent);
select xmlparse(content '<?xml version="1.0" encoding="latin1"?><a/>');
select xmlparse(content '<?xml version="1.0" standalone="maybe"?><a/>');
select xmlparse(content '<?xml version="1.0"standalone="yes"?><a/>');
select xmlparse(content '<?xml encoding="utf-8"?><a/>');
select xmlparse(content '<?xml version="1.0" ?>x');
select xmlparse(document '<?xml version="1.0" encoding="latin1"?><a/>');
select xmlserialize(document '<?xml version="1.0" encoding="latin1"?><a>é</a>' as text indent);
create temp view xv as select xmlelement(name a, xmlattributes(x as b), xmlconcat(x::xml, 'y'), xmlforest(x, 1 as "y z")) e, x::xml is document d, not (x::xml is document) nd, xmlpi(name p) p, xmlparse(document x strip whitespace) q, xmlroot(x::xml, version no value) r from (values ('<a/>')) v(x);
select pg_get_viewdef('xv', true);
select pg_get_viewdef('xv', false);
select * from xv;
select xmlagg(x order by x::text desc) from (values ('<a/>'::xml), ('<b/>')) v(x);
select '<a/>'::xml = '<a/>'::xml;
select xmlelement(name a, (select array_agg(x) from generate_series(1,3) x));
select xmlelement(name a, row(1,'<'));
select xmlelement(name a, 1.5::numeric, 'x'::name, null::int, true);
select xmlelement(name a, '12:34:56'::time, '12:34:56+02'::timetz, '1 day'::interval);
select xmlforest();
select xmlelement(name x, xmlattributes(null as a));
select xmlcomment(null), xmlpi(name a, null), xmlroot(null, version '1');
select xmlserialize(document null as text);
select xmlserialize(content 'x' as int);
select xmlserialize(document '<a/>' as varchar(2));
select xmlparse(document '<a/>' preserve whitespace), xmlparse(content '  ' strip whitespace);
-- P1-355b: XPath 1.0, xpath(), xpath_exists(), XMLEXISTS, XMLTABLE
select xpath('/a/b', '<a><b>1</b><b x="2"/></a>');
select xpath('//@*', '<a p="1" q="&lt;"><b r="é"/></a>');
select xpath('//text()', '<a>x<![CDATA[<y>]]>z<b>é</b></a>');
select xpath('//comment() | //processing-instruction()', '<a><!--c--><?p d?><?q?></a>');
select xpath('//processing-instruction("q")', '<a><?p d?><?q e?></a>');
select xpath('/a/*[2]', '<a><b/><c/><d/></a>'), xpath('/a/*[last()]', '<a><b/><c/><d/></a>');
select xpath('/a/*[position() > 1 and position() < 3]', '<a><b/><c/><d/></a>');
select xpath('//c/ancestor::*', '<a><b><c/></b></a>'), xpath('//c/ancestor-or-self::*[1]', '<a><b><c/></b></a>');
select xpath('//c/preceding::*', '<a><x/><b><y/><c/></b><z/></a>'), xpath('//c/following::*', '<a><x/><b><c/><y/></b><z/></a>');
select xpath('//c/preceding-sibling::*[1]', '<a><x/><y/><c/></a>'), xpath('//c/following-sibling::*', '<a><c/><x/><y/></a>');
select xpath('//c/..', '<a><b><c/></b></a>'), xpath('//c/parent::node()', '<a><b><c/></b></a>');
select xpath('/a/b//d', '<a><b><c><d>1</d></c><d>2</d></b></a>'), xpath('//b[d]', '<a><b><d/></b><b/></a>');
select xpath('descendant::*', '<a><b><c/></b></a>'), xpath('descendant-or-self::node()', '<a>t<b/></a>');
select xpath('/a/self::a', '<a/>'), xpath('/a/self::b', '<a/>'), xpath('/', '<a>x</a>');
select xpath('//@x/..', '<a><b x="1"/></a>'), xpath('//@x/following::*', '<a><b x="1"><c/></b><d/></a>');
select xpath('//namespace::*', '<a xmlns:p="http://u1" xmlns="http://u0"><b xmlns:q="http://u2"/></a>');
select xpath('/a/b/namespace::*', '<a xmlns:p="http://u1" xmlns:r="http://u3"><b xmlns:q="http://u2" xmlns:p="http://u4"/></a>');
select xpath('name(//namespace::p)', '<a xmlns:p="http://u1"/>'), xpath('local-name(//namespace::p)', '<a xmlns:p="http://u1"/>');
select xpath('//p:b', '<a xmlns:x="http://u"><x:b>1</x:b><b>2</b></a>', array[array['p', 'http://u']]);
select xpath('//p:*', '<a xmlns:x="http://u"><x:b><c/></x:b><x:d x:e="1"/></a>', array[array['p', 'http://u']]);
select xpath('//@p:e', '<a xmlns:x="http://u"><x:d x:e="1" e="2"/></a>', array[array['p', 'http://u']]);
select xpath('/p:a/p:b', '<a xmlns="http://u"><b><c xmlns="http://v"/><d/></b></a>', array[array['p', 'http://u']]);
select xpath('//q:c', '<a xmlns="http://u"><b><c xmlns="http://v"/></b></a>', array[array['p', 'http://u'], array['q', 'http://v']]);
select xpath('/a/b', '<a xmlns:x="http://u" x:at="1"><b x:y="2"><x:c/></b></a>');
select xpath('//b', '<a xml:lang="en"><b xml:lang="fr"/></a>');
select xpath('name(/*)', '<x:a xmlns:x="http://u"/>'), xpath('local-name(/*)', '<x:a xmlns:x="http://u"/>'), xpath('namespace-uri(/*)', '<x:a xmlns:x="http://u"/>');
select xpath('name(/a/@*)', '<a xmlns:x="http://u" x:b="1"/>'), xpath('name(/a/text())', '<a>t</a>'), xpath('name(//processing-instruction())', '<a><?pi?></a>');
select xpath('string(/a)', '<a>x<b>y</b><!--c-->z</a>'), xpath('string()', '<a>x</a>'), xpath('string(/nothing)', '<a/>');
select xpath('count(/a/*) + 1', '<a><b/><c/></a>'), xpath('1 div 0', '<a/>'), xpath('-1 div 0', '<a/>'), xpath('0 div 0', '<a/>');
select xpath('7 mod 3', '<a/>'), xpath('-7 mod 3', '<a/>'), xpath('7.5 mod 2', '<a/>'), xpath('- - 2', '<a/>'), xpath('2*3-1', '<a/>');
select xpath('1 div 3', '<a/>'), xpath('100000000000', '<a/>'), xpath('0.000001', '<a/>'), xpath('.5', '<a/>'), xpath('1.0', '<a/>');
select xpath('number("  12.5 ")', '<a/>'), xpath('number("1e3")', '<a/>'), xpath('number("x")', '<a/>'), xpath('number(true())', '<a/>');
select xpath('sum(//b)', '<a><b>1</b><b>2.5</b></a>'), xpath('sum(//b)', '<a><b>1</b><b>x</b></a>');
select xpath('floor(-1.5)', '<a/>'), xpath('ceiling(1.2)', '<a/>'), xpath('round(2.5)', '<a/>'), xpath('round(-2.5)', '<a/>'), xpath('round(-0.4)', '<a/>');
select xpath('concat("a", 1, true())', '<a/>'), xpath('starts-with("abc", "ab")', '<a/>'), xpath('contains("abc", "d")', '<a/>');
select xpath('substring-before("a/b/c", "/")', '<a/>'), xpath('substring-after("a/b/c", "/")', '<a/>'), xpath('substring-after("abc", "x")', '<a/>');
select xpath('substring("12345", 2, 3)', '<a/>'), xpath('substring("12345", 1.5, 2.6)', '<a/>'), xpath('substring("12345", 0, 3)', '<a/>'), xpath('substring("12345", -42, 1 div 0)', '<a/>');
select xpath('string-length("héllo")', '<a/>'), xpath('normalize-space("  a  b
 c ")', '<a/>'), xpath('translate("bar", "abc", "ABC")', '<a/>'), xpath('translate("--aaa--", "abc-", "ABC")', '<a/>');
select xpath('boolean(/a/b)', '<a/>'), xpath('not(1)', '<a/>'), xpath('true() and false() or true()', '<a/>');
select xpath('lang("en")', '<a xml:lang="en-US"/>'), xpath('//b[lang("fr")]', '<a xml:lang="fr"><b/></a>');
select xpath('/a/b = 2', '<a><b>1</b><b>2</b></a>'), xpath('/a/b != 2', '<a><b>2</b></a>'), xpath('/a/b < /a/c', '<a><b>1</b><c>0</c><c>3</c></a>');
select xpath('/a/b = "x"', '<a><b>x</b></a>'), xpath('/a/b = true()', '<a/>'), xpath('/a/b = /a/c', '<a><b>1</b><c>1</c></a>');
select xpath('1 = "1"', '<a/>'), xpath('"a" < "b"', '<a/>'), xpath('true() > false()', '<a/>'), xpath('2 >= 2.0', '<a/>');
select xpath('(//b)[2]', '<a><b>1</b><c><b>2</b></c></a>'), xpath('//b[2]', '<a><b>1</b><c><b>2</b></c></a>');
select xpath('(/a/b | /a/c)[last()]', '<a><c/><b/></a>'), xpath('//b | //b', '<a><b/></a>');
select xpath('id("k2")', '<a><b xml:id="k1"/><c xml:id="k2"/></a>');
select xpath('"it''s"', '<a/>'), xpath('''<x>&amp;''', '<a/>');
select xpath('/a/text()', '<a>&#xe9;&lt;</a>'), xpath('/a', '<a b="&#xe9;">&#xe9;</a>');
select xpath('/a', '<?xml version="1.0" encoding="latin1"?><a/>'), xpath('/*', '<!DOCTYPE a [<!ENTITY e "x">]><a/>');
select xpath('/a', '<a>');
select xpath('/a', 'not xml');
select xpath('/a[', '<a/>');
select xpath('/a/b c', '<a/>');
select xpath('foo()', '<a/>');
select xpath('$v', '<a/>');
select xpath('//x:b', '<a/>');
select xpath('count(1)', '<a/>');
select xpath('/a', '<a/>', array['x']);
select xpath('/a', '<a/>', array[array['x', null]]);
select xpath('/a', '<a/>', '{}'), xpath(null, '<a/>'), xpath('/a', null);
select xpath_exists('//b', '<a><b/></a>'), xpath_exists('//c', '<a><b/></a>'), xpath_exists('false()', '<a/>');
select xmlexists('//b' passing '<a><b/></a>'), xmlexists('//c' passing by value '<a><b/></a>' by ref);
select xmlexists('//b' passing null), xpath_exists('/x:a', '<a xmlns="http://u"/>', array[array['x', 'http://u']]);
select * from xmltable('/r/i' passing '<r><i a="1">x</i><i a="2"/><i>z</i></r>' columns a int path '@a', t text path '.', o for ordinality, d text path 'missing' default 'dflt', n numeric path 'string-length(.)');
select * from xmltable('/r/i' passing '<r><i>1</i></r>' columns b bool path '. = 1', i int path '. = 1', f float8 path '. div 3', x xml path '. = 1', s varchar(3) path 'concat(., "abcdef")');
select * from xmltable('/r/i' passing '<r><i><b>1</b><b>2</b></i></r>' columns x xml path 'b', t text path 'b[1]', a xml path 'b/text()');
select * from xmltable('/r/i' passing '<r><i/></r>' columns x xml path '.', y xml path '/', z xml path '"<&>"', w text path 'name(.)');
select * from xmltable(xmlnamespaces('http://u' as p, 'http://v' as q), '/p:r/q:i' passing '<r xmlns="http://u"><i xmlns="http://v">1</i></r>' columns v int path '.');
select * from xmltable('count(/r)' passing '<r/>' columns a int path '.');
select * from xmltable('/r/i' passing '<r><i/></r>' columns a int path '.' not null);
select * from xmltable('/r/i' passing '<r><i/></r>' columns a int path '');
select * from xmltable('' passing '<r/>' columns a int);
select * from xmltable(null passing '<r/>' columns a int);
select * from xmltable('/r' passing '<r/>' columns a int path null);
select * from xmltable(xmlnamespaces(null as p), '/r' passing '<r/>' columns a int);
select * from xmltable('/r' passing null columns a int);
select * from xmltable('/r' passing '<r/>' columns a for ordinality, b for ordinality);
select * from xmltable('/r' passing '<r/>' columns a int, a text);
select * from xmltable(xmlnamespaces('http://u' as p, 'http://v' as p), '/r' passing '<r/>' columns a int);
select * from xmltable(xmlnamespaces(default 'http://u', default 'http://v'), '/r' passing '<r/>' columns a int);
select * from xmltable('/r' passing '<r>x</r>' columns a int path '.');
select * from xmltable('/r' passing 1 columns a int);
select * from xmltable('/r[' passing '<r/>' columns a int);
select x.v, t.* from (values ('<r><i>1</i><i>2</i></r>'), ('<r><i>3</i></r>')) x(v), lateral xmltable('/r/i' passing x.v::xml columns n for ordinality, i int path '.') t;
create temp view xtv as select * from xmltable(xmlnamespaces('http://u' as p, default 'http://d'), '/p:r' passing '<r xmlns="http://u"/>' columns "A b" int path '@a' default 5 not null, o for ordinality, c varchar(3) default 'x') as t(x, y);
select pg_get_viewdef('xtv', true);
explain (costs off, verbose) select * from xtv;
explain (costs off, verbose, format json) select * from xmltable('/r' passing '<r/>' columns a int);
select (xpath('/', '<a b="é">é</a>'))[1]::text, (xpath('/', '<?xml version="1.1" standalone="yes"?><a/>'))[1]::text;
select * from xmltable('/a' passing '<a b="é">é<c d="é"/></a>' columns x xml path '/', y xml path '.', z xml path 'c', t text path '@b');
select xpath('count(//node())', '<!DOCTYPE a><a>t<!--c--><b x="1"/></a>'), xpath('/node()', '<!DOCTYPE a><!--c--><a/>'), xpath('//b[@x][1]/@x', '<a><b/><b x="1"/><b x="2"/></a>');
select xpath('//*[local-name() = "b"]', '<a xmlns:p="http://p"><p:b/><b/></a>'), xpath('name(/a/b/..)', '<a><b/></a>'), xpath('//b/@*/../@y', '<a><b x="1" y="2"/></a>');
select xpath('/a/b[2]/preceding-sibling::node()', '<a>t<b/>u<b/></a>'), xpath('//text()[2]', '<a>t<b/>u</a>'), xpath('/a/b[1][@x]', '<a><b/><b x="1"/></a>');
select xpath('//b[. = ../c]', '<a><b>1</b><b>2</b><c>2</c></a>'), xpath('/a/*[self::b or self::c]', '<a><b/><d/><c/></a>'), xpath('//@x | /a', '<a x="1"><b x="2"/></a>');
select xpath('/a/namespace::*[name() = "p"]', '<a xmlns:p="http://p"/>'), xpath('count(/a/namespace::*)', '<a xmlns:p="http://p" xmlns="http://d"/>');
select xpath('3 > 2 > 1', '<a/>'), xpath('1 + 2 = 3 and 4 != 5', '<a/>'), xpath('"10" > "9"', '<a/>'), xpath('/a/b > 1', '<a><b>x</b><b>2</b></a>');
select xpath('-0', '<a/>'), xpath('0.1 + 0.2', '<a/>'), xpath('1e3', '<a/>'), xpath('123456789012', '<a/>'), xpath('1 div 7 * 1000000000000', '<a/>');
select * from xmltable('/a/b' passing '<a><b>0.1</b><b>1e10</b><b>-0.0000001</b><b>x</b></a>' columns n text path 'number(.)', s text path 'string(number(.) * 3)', k text path '. * 1 = . * 1');
