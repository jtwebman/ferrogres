-- P1-366: GiST tsvector_ops page contents. Stock chooses at random among
-- equally good downlinks (gistchoose), so only a tree without a choice is
-- reproducible: the first split of the root leaf page. Each table gets rows
-- until the index has split once (three pages), through inserts into an
-- empty index (`_i`) and through CREATE INDEX with fillfactor 100 (`_b`;
-- the default 90 splits earlier and then chooses at random); then every page's
-- bytes (but the LSN and the split's NSN) are compared. Datasets differ in
-- vocabulary, lexemes per row, rows with signature keys, and siglen.
CREATE EXTENSION pageinspect;
CREATE FUNCTION mk(seed int, vocab int, wmin int, wvar int, nbig int, siglen int) RETURNS void AS $$
DECLARE
  opt text := CASE WHEN siglen > 0 THEN ' tsvector_ops (siglen = ' || siglen || ')' ELSE '' END;
  i int := 0;
  sz bigint := 0;
  t text := 'ts' || seed;
BEGIN
  EXECUTE format('CREATE TABLE %s_i (v tsvector)', t);
  EXECUTE format('CREATE INDEX %s_ii ON %s_i USING gist (v%s)', t, t, opt);
  WHILE sz < 3 * 8192 LOOP
    i := i + 1;
    EXECUTE format($q$INSERT INTO %s_i SELECT (SELECT string_agg('w' || (abs(hashint4(%s + k)::bigint) %% %s), ' ')
       FROM generate_series(1, CASE WHEN %s %% 50 < %s THEN 140 ELSE %s + %s %% (%s + 1) END) k)::tsvector$q$,
       t, (seed * 1000 + i) * 7919, vocab, i, nbig, wmin, i, wvar);
    EXECUTE format('SELECT pg_relation_size(%L)', t || '_ii') INTO sz;
  END LOOP;
  EXECUTE format('CREATE TABLE %s_b AS SELECT * FROM %s_i', t, t);
  EXECUTE format('CREATE INDEX %s_bi ON %s_b USING gist (v%s) WITH (fillfactor = 100)', t, t, opt);
END $$ LANGUAGE plpgsql;
SELECT mk(1, 600, 3, 8, 0, 0);
SELECT mk(2, 50, 2, 4, 0, 0);
SELECT mk(3, 5000, 5, 20, 3, 0);
SELECT mk(4, 300, 3, 10, 10, 0);
SELECT mk(5, 600, 3, 8, 0, 20);
SELECT mk(6, 2000, 5, 30, 5, 100);
SELECT mk(7, 200, 10, 40, 20, 8);
SELECT mk(8, 100000, 1, 3, 0, 0);
SELECT c.relname, n, md5(substring(p from 9 for 8168) || substring(p from 8185))
FROM pg_class c, generate_series(0, 20) n, LATERAL (SELECT get_raw_page(c.relname, n) AS p) g
WHERE c.relname ~ '^ts[0-9]_[ib]i$' AND n < pg_relation_size(c.oid) / 8192 ORDER BY 1, 2;
