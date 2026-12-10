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
