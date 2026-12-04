-- P1-202: parameterized TID scans as the inner side of nested loops
-- (tidpath.c BuildParameterizedTidPaths), with costs.
CREATE TABLE tj(id integer, v text);
INSERT INTO tj VALUES (1, 'a'), (2, 'b'), (3, 'c');
CREATE TABLE tk(id integer, t tid);
INSERT INTO tk VALUES (1, '(0,1)'), (2, '(0,3)'), (3, '(0,9)');
SET enable_hashjoin TO off;
EXPLAIN SELECT t1.ctid, t1.*, t2.ctid, t2.*
FROM tj t1 JOIN tj t2 ON t1.ctid = t2.ctid WHERE t1.id = 1;
SELECT t1.ctid, t1.*, t2.ctid, t2.*
FROM tj t1 JOIN tj t2 ON t1.ctid = t2.ctid WHERE t1.id = 1;
EXPLAIN (COSTS OFF) SELECT t1.ctid, t1.*, t2.ctid, t2.*
FROM tj t1 LEFT JOIN tj t2 ON t1.ctid = t2.ctid WHERE t1.id = 1;
SELECT t1.ctid, t1.*, t2.ctid, t2.*
FROM tj t1 LEFT JOIN tj t2 ON t1.ctid = t2.ctid WHERE t1.id = 1;
-- a stored tid column joined to ctid, with a filter on the inner side
SET enable_mergejoin TO off;
EXPLAIN (COSTS OFF) SELECT k.id, j.v FROM tk k JOIN tj j ON j.ctid = k.t WHERE k.id < 3 AND j.v <> 'z';
SELECT k.id, j.v FROM tk k JOIN tj j ON j.ctid = k.t WHERE k.id < 3 AND j.v <> 'z' ORDER BY 1;
EXPLAIN (COSTS OFF) SELECT k.id, j.v FROM tk k LEFT JOIN tj j ON j.ctid = k.t ORDER BY 1;
SELECT k.id, j.v FROM tk k LEFT JOIN tj j ON j.ctid = k.t ORDER BY 1;
RESET enable_mergejoin;
SET enable_tidscan TO off;
EXPLAIN (COSTS OFF) SELECT t1.ctid, t2.ctid
FROM tj t1 JOIN tj t2 ON t1.ctid = t2.ctid WHERE t1.id = 1;
RESET enable_tidscan;
RESET enable_hashjoin;
DROP TABLE tj, tk;
