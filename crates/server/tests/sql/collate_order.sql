-- P1-326: libc strcoll ordering (run in a libc en_US.UTF-8 database and a C one).
CREATE TABLE o (i serial, t text, v varchar(20), c char(8));
INSERT INTO o (t) VALUES
 ('abc'), ('Abc'), ('ABC'), ('aBc'), ('äbc'), ('Äbc'), ('abd'), ('b'), ('B'), ('a'), ('A'), ('ä'), ('Ä'),
 ('z'), ('Z'), ('é'), ('e'), ('E'), ('É'), ('éa'), ('eb'), ('ea'), ('ß'), ('ss'), ('st'), ('sr'), ('SS'),
 ('æ'), ('ae'), ('af'), ('Æ'), ('ﬁ'), ('fi'), ('fj'), ('ǅ'), ('ǆ'), ('Ǆ'), ('dz'), ('ea1'), ('ea0'),
 ('a-b'), ('a b'), ('ab'), ('a_b'), ('a.b'), ('-a'), ('_a'), ('1'), ('10'), ('2'), ('0'), ('1a'), ('a1'),
 ('İ'), ('ı'), ('i'), ('I'), ('ø'), ('o'), ('ö'), ('ñ'), ('n'), ('nz'), ('ń'), ('ł'), ('l'), ('m'),
 ('ÀÉÎ'), ('àéî'), ('aei'), ('Aei'), ('ÅÅ'), ('åå'), ('aa'), ('Ça'), ('ça'), ('ca'), ('cb'), ('çb'),
 ('Привет'), ('привет'), ('αβγ'), ('Αβγ'), ('漢字'), ('日本'), ('aα'), ('aβ'), ('ab' || E'́'), ('');
UPDATE o SET v = t, c = t;
SELECT t FROM o ORDER BY t, i;
SELECT t FROM o ORDER BY t DESC, i;
SELECT v FROM o ORDER BY v, i;
SELECT c FROM o ORDER BY c, i;
SELECT t FROM o ORDER BY t COLLATE "C", i;
SELECT t FROM o ORDER BY t COLLATE "en_US.UTF-8", i;
SELECT t FROM o ORDER BY lower(t), t, i;
SELECT min(t), max(t), min(v), max(v), min(c), max(c) FROM o;
SELECT t, count(*) FROM o GROUP BY t ORDER BY t;
SELECT DISTINCT t FROM o ORDER BY t;
SELECT t, rank() OVER (ORDER BY t), lag(t) OVER (ORDER BY t, i) FROM o ORDER BY t, i;
SELECT a.t, b.t, a.t < b.t, a.t <= b.t, a.t > b.t, a.t >= b.t, a.t = b.t, a.t <> b.t, btrim(a.t) > b.t
  FROM o a JOIN o b ON a.i % 11 = b.i % 11 AND a.i < b.i ORDER BY a.i, b.i;
SELECT t FROM o WHERE t > 'b' ORDER BY t, i;
SELECT t FROM o WHERE t BETWEEN 'a' AND 'b' ORDER BY t, i;
SELECT t FROM o WHERE t < 'Ab' ORDER BY t, i;
SELECT t FROM o WHERE t >= 'ß' ORDER BY t, i;
SELECT t FROM o WHERE v >= 'é' AND v < 'f' ORDER BY v, i;
CREATE INDEX o_t ON o (t);
CREATE INDEX o_v ON o (v);
SET enable_seqscan = off;
SET enable_sort = off;
SELECT t FROM o ORDER BY t;
SELECT t FROM o ORDER BY t DESC;
SELECT t FROM o WHERE t > 'b' ORDER BY t;
SELECT t FROM o WHERE t >= 'a' AND t < 'B' ORDER BY t;
SELECT t FROM o WHERE t = 'ä';
SELECT v FROM o WHERE v <= 'Ab' ORDER BY v DESC;
RESET enable_seqscan;
RESET enable_sort;
CREATE TABLE o2 AS SELECT t FROM o ORDER BY t, i;
CREATE INDEX o2_t ON o2 (t text_pattern_ops);
SELECT t FROM o2 WHERE t LIKE 'a%' ORDER BY t COLLATE "C";
CLUSTER o USING o_t;
SELECT t FROM o ORDER BY ctid;
CREATE TABLE p (a text, b text);
INSERT INTO p SELECT t, t FROM o;
SELECT a, b FROM p ORDER BY a, b LIMIT 20;
SELECT a, b FROM p WHERE (a, b) > ('b', 'b') ORDER BY a, b;
SELECT array_agg(t ORDER BY t) FROM o WHERE i < 30;
SELECT t FROM o WHERE t = ANY (ARRAY['ä', 'Ä']) ORDER BY t;
SELECT (ARRAY['b', 'ä', 'A', 'a'])[1] < 'a', ARRAY['b', 'ä', 'A'] < ARRAY['b', 'Ä', 'A'], ROW('a', 'Ä') < ROW('a', 'ä');
SELECT string_agg(t, ',' ORDER BY t) FROM o WHERE i < 20;
SELECT t, nth_value(t, 3) OVER (ORDER BY t, i) FROM o WHERE i < 15 ORDER BY t, i;

-- citext
CREATE EXTENSION citext;
CREATE TABLE cx (id serial, c citext);
INSERT INTO cx (c) SELECT t FROM o;
SELECT c FROM cx ORDER BY c, id;
SELECT c FROM cx ORDER BY c DESC, id;
SELECT min(c), max(c) FROM cx;
SELECT sign(citext_cmp(a.c, b.c)), a.c < b.c, a.c >= b.c, a.c = b.c FROM cx a JOIN cx b ON a.id % 13 = b.id % 13 AND a.id < b.id ORDER BY a.id, b.id;
CREATE INDEX cx_c ON cx (c);
SET enable_seqscan = off;
SET enable_sort = off;
SELECT c FROM cx ORDER BY c;
SELECT c FROM cx WHERE c > 'b' ORDER BY c;
SELECT c FROM cx WHERE c BETWEEN 'a' AND 'B' ORDER BY c;
RESET enable_seqscan;
RESET enable_sort;
