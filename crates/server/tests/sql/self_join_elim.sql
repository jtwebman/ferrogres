-- P1-233: self-join elimination (analyzejoins.c remove_useless_self_joins).
-- An inner join of a table with itself whose equated columns (or matching
-- constant restrictions) cover a unique index is a scan of one of them.
CREATE TABLE sje (a int UNIQUE, b int, c int UNIQUE);
INSERT INTO sje VALUES (1, NULL, 2), (NULL, 2, NULL), (2, 1, 1), (3, 1, 3);
CREATE TABLE sje_pk (id int PRIMARY KEY, code int);
INSERT INTO sje_pk VALUES (1, 1), (2, 1), (3, NULL);
CREATE TABLE sje_x (v int);
INSERT INTO sje_x VALUES (1), (5);
SET enable_hashjoin = off;
SET enable_mergejoin = off;

-- removed: the kept relation is the later one, `x = x` is `x IS NOT NULL`
EXPLAIN (COSTS OFF)
SELECT p.* FROM sje p, sje q WHERE q.a = p.a AND q.b = q.a - 1;
SELECT p.* FROM sje p, sje q WHERE q.a = p.a AND q.b = q.a - 1;
-- a semi join reduced to an inner join first
EXPLAIN (COSTS OFF)
SELECT * FROM sje p WHERE EXISTS (SELECT * FROM sje q WHERE q.a = p.a AND q.b < 10);
SELECT * FROM sje p WHERE EXISTS (SELECT * FROM sje q WHERE q.a = p.a AND q.b < 10) ORDER BY a;
-- three in a row; quals of both are kept, duplicates once
EXPLAIN (COSTS OFF)
SELECT * FROM sje t1 JOIN sje t2 ON t1.a = t2.a AND t1.b = t2.b
  JOIN sje t3 ON t2.a = t3.a AND t2.b + 1 = t3.b + 1;
EXPLAIN (COSTS OFF)
SELECT * FROM sje t1, sje t2 WHERE t1.a = t2.a AND t1.b > 0 AND t2.b > 0;
-- a NOT NULL key needs no test
EXPLAIN (COSTS OFF)
SELECT * FROM sje_pk e1, sje_pk e2 WHERE e1.id = e2.id AND e2.code <> e1.code;
SELECT * FROM sje_pk e1, sje_pk e2 WHERE e1.id = e2.id AND e2.code <> e1.code;
-- under an outer join, and inside its nullable side
EXPLAIN (COSTS OFF)
SELECT * FROM sje x JOIN sje y ON x.a = y.a LEFT JOIN sje_x z ON x.a = z.v;
EXPLAIN (COSTS OFF)
SELECT z.v, y FROM sje_x z LEFT JOIN (sje y JOIN sje y2 ON y.a = y2.a) ON true;
SELECT z.v, y FROM sje_x z LEFT JOIN (sje y JOIN sje y2 ON y.a = y2.a) ON z.v = y.a ORDER BY 1;
SELECT z.v, y2 FROM sje_x z LEFT JOIN (sje y JOIN sje y2 ON y.a = y2.a) ON z.v = y.a ORDER BY 1;
-- quals of a join that goes move up
EXPLAIN (COSTS OFF)
SELECT * FROM (sje a1 JOIN sje a2 ON a1.a = a2.a AND a1.b > 0) LEFT JOIN sje_x x ON x.v = a1.b;
SELECT * FROM (sje a1 JOIN sje a2 ON a1.a = a2.a AND a1.b > 0) LEFT JOIN sje_x x ON x.v = a1.b;
-- a subquery reading the removed relation
EXPLAIN (COSTS OFF)
SELECT t1.a, (SELECT a FROM sje WHERE a = t2.a AND a = t1.a) FROM sje t1, sje t2 WHERE t1.a = t2.a;
SELECT t1.a, (SELECT a FROM sje WHERE a = t2.a AND a = t1.a) FROM sje t1, sje t2 WHERE t1.a = t2.a ORDER BY 1;
-- uniqueness from matching constant restrictions
EXPLAIN (COSTS OFF)
SELECT * FROM sje j1, sje j2 WHERE j1.b = j2.b AND j1.a = 2 AND j2.a = 2;
SELECT * FROM sje j1, sje j2 WHERE j1.b = j2.b AND j1.a = 2 AND j2.a = 2;
EXPLAIN (COSTS OFF)
SELECT * FROM sje j1, sje j2 WHERE j1.b = j2.b AND 1 = j1.a AND j2.a = 1;
-- no `x = x` join qual at all: the restrictions alone prove it
EXPLAIN (COSTS OFF)
SELECT * FROM sje j1, sje j2 WHERE j1.b = j2.c AND j1.a = 1 AND j2.a = 1;
SELECT * FROM sje j1, sje j2 WHERE j1.b = j2.c AND j1.a = 2 AND j2.a = 2;
-- an expression index
CREATE UNIQUE INDEX sje_fn_idx ON sje ((a * a));
EXPLAIN (COSTS OFF)
SELECT * FROM sje j1, sje j2 WHERE j1.b = j2.b AND j1.a * j1.a = 1 AND j2.a * j2.a = 1;
DROP INDEX sje_fn_idx;
-- both locked alike
EXPLAIN (COSTS OFF)
SELECT a1.a FROM sje a1, sje a2 WHERE a1.a = a2.a FOR UPDATE;
SELECT a1.a FROM sje a1, sje a2 WHERE a1.a = a2.a ORDER BY 1 FOR UPDATE;
EXPLAIN (COSTS OFF)
SELECT * FROM sje_x x, sje a1, sje a2 WHERE a1.a = a2.a FOR UPDATE OF a2, x, a1;
SELECT * FROM sje_x x, sje a1, sje a2 WHERE a1.a = a2.a FOR UPDATE OF a2, x, a1;

-- not removed
-- different unique columns
EXPLAIN (COSTS OFF)
SELECT * FROM sje t1, sje t2 WHERE t1.a = t2.c AND t1.b IS NOT NULL;
-- different constants
EXPLAIN (COSTS OFF)
SELECT * FROM sje j1, sje j2 WHERE j1.b = j2.b AND j1.a = 2 AND j2.a = 3;
SELECT * FROM sje j1, sje j2 WHERE j1.b = j2.b AND j1.a = 2 AND j2.a = 3;
-- a restriction on one side only
EXPLAIN (COSTS OFF)
SELECT * FROM sje j1, sje j2 WHERE j1.b = j2.b AND j1.a = 2;
-- not unique
EXPLAIN (COSTS OFF)
SELECT * FROM sje j1, sje j2 WHERE j1.b = j2.b;
-- on different sides of an outer join
EXPLAIN (COSTS OFF)
SELECT * FROM sje t1 LEFT JOIN sje t2 ON t1.a = t2.a;
-- locked differently
EXPLAIN (COSTS OFF)
SELECT * FROM sje a1, sje a2 WHERE a1.a = a2.a FOR SHARE OF a1;
-- the result relation
EXPLAIN (COSTS OFF)
UPDATE sje sq SET b = 1 FROM sje AS sz WHERE sq.a = sz.a;
-- TABLESAMPLE
EXPLAIN (COSTS OFF)
SELECT * FROM sje t1, sje TABLESAMPLE system (50) REPEATABLE (1) t2 WHERE t1.a = t2.a;
-- switched off
SET enable_self_join_elimination = off;
EXPLAIN (COSTS OFF)
SELECT * FROM sje t1, sje t2 WHERE t1.a = t2.a;
RESET enable_self_join_elimination;
RESET enable_hashjoin;
RESET enable_mergejoin;
DROP TABLE sje, sje_pk, sje_x;
