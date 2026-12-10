CREATE EXTENSION xml2;
SELECT xml_encode_special_chars('<a href="x">&''</a>');
SELECT xml_valid('<a/>'), xml_valid('<a>');
SELECT xpath_nodeset('<a x="1" y="&lt;2"><b>t&amp;u</b><b/><!--c--><?p d?></a>', '@*|b|comment()|processing-instruction()');
SELECT xpath_nodeset('<a><b>1</b><b>2</b></a>', '//b', 'top', 'sep');
SELECT xpath_nodeset('<a><b>1</b><b>2</b></a>', '//b/text()', 'sep');
SELECT xpath_nodeset('<a xmlns:p="u"><p:b q="1"/></a>', '/a/p:b');
SELECT xpath_nodeset('<?xml version="1.0" standalone="yes"?><a><b/></a>', '/');
SELECT xpath_nodeset('<a><b/></a>', '/'), xpath_nodeset('<?xml version="1.1"?><a/>', '/');
SELECT xpath_nodeset('<a x="é">é&#13;</a>', '/a|/a/@x|/a/text()');
SELECT xpath_nodeset('<a><b>1</b></a>', 'count(b)');
SELECT xpath_nodeset('<a><b>1</b></a>', 'b = 1');
SELECT xpath_nodeset('<a><b>1</b></a>', 'string(b)');
SELECT xpath_nodeset('<a>', '/a');
SELECT xpath_nodeset('<a/>', '/a[');
SELECT xpath_nodeset('<a/>', 'foo(1)');
SELECT xpath_list('<a><b>1</b><b x="y">2</b><b/></a>', '//b|//@x');
SELECT xpath_list('<a><b>1</b><b>2</b></a>', '//b', ' / ');
SELECT xpath_list('<a/>', 'false()');
SELECT xpath_string('<a><b>x &amp; y</b><b>z</b></a>', '//b');
SELECT xpath_string('<a/>', '/nothing'), xpath_string('<a>', '/a') IS NULL;
SELECT xpath_number('<a><b>12.5</b></a>', 'b'), xpath_number('<a><b>x</b></a>', 'b'), xpath_number('<a><b/><b/></a>', 'count(b)');
SELECT xpath_number('<a/>', 'true()'), xpath_number('<a>', 'b');
SELECT xpath_bool('<a><b/></a>', 'b'), xpath_bool('<a/>', 'b'), xpath_bool('<a>', 'b'), xpath_bool('<a/>', '"x"');
SELECT xpath_string('<a>x</a>', '/a[');
SELECT xslt_process('<a/>', '<x/>');
CREATE TABLE docs (id int, doc text, flag bool);
INSERT INTO docs VALUES
  (1, '<r><i n="a">1</i><i n="b">2</i><j>x</j></r>', true),
  (2, '<r><i>3</i></r>', true),
  (3, 'not xml', true),
  (4, NULL, true),
  (5, '<r/>', false);
SELECT * FROM xpath_table('id', 'doc', 'docs', '/r/i|/r/i/@n|/r/j', 'flag') AS t(id int, i int, n text, j text) ORDER BY 1, 2;
SELECT * FROM xpath_table('id', 'doc', 'docs', '/r/i|string(/r/j)', 'true') AS t(id int, i text, j text, extra text) ORDER BY 1, 2;
SELECT * FROM xpath_table('id', 'doc', 'docs', 'count(/r/i)', 'true') AS t(id int, c text);
SELECT * FROM xpath_table('id', 'doc', 'docs', '/r/i', 'id = 1') AS t(id int);
SELECT * FROM xpath_table('id', 'doc, flag', 'docs', '/r/i', 'true') AS t(id int, i int);
SELECT * FROM xpath_table('id', 'doc', 'docs', '/r/i[', 'id = 1') AS t(id int, i int);
SELECT * FROM xpath_table('id', 'doc', 'docs', '/r/i', 'id = 1') AS t(id int, i date);
SELECT * FROM xpath_table('id', 'doc', 'nosuch', '/r/i', 'true') AS t(id int, i int);
CREATE INDEX docs_idx ON docs (xpath_string(doc, '/r/j'));
SELECT id FROM docs WHERE xpath_string(doc, '/r/j') = 'x';
