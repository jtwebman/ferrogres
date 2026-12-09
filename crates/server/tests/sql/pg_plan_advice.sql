-- pg_plan_advice: gather, partitionwise, scan and set operation advice
-- (cases from contrib/pg_plan_advice/sql/{gather,partitionwise,scan}.sql)
LOAD 'pg_plan_advice';
SET max_parallel_workers_per_gather = 1;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET min_parallel_table_scan_size = 0;
SET debug_parallel_query = off;

CREATE TABLE pa_dim (id serial primary key, dim text)
	WITH (autovacuum_enabled = false);
INSERT INTO pa_dim (dim) SELECT md5(g::text) FROM generate_series(1,100) g;
VACUUM ANALYZE pa_dim;
CREATE TABLE pa_fact (
	id int not null,
	dim_id integer not null references pa_dim (id)
) WITH (autovacuum_enabled = false);
INSERT INTO pa_fact SELECT g, (g%3)+1 FROM generate_series(1,20000) g;
VACUUM ANALYZE pa_fact;

-- gather advice on a join and on its relations; Disabled nodes
BEGIN;
SET LOCAL pg_plan_advice.advice = 'gather((f d))';
EXPLAIN (COSTS OFF, PLAN_ADVICE)
	SELECT * FROM pa_fact f JOIN pa_dim d ON f.dim_id = d.id;
SET LOCAL pg_plan_advice.advice = 'gather(f d)';
EXPLAIN (COSTS OFF, PLAN_ADVICE)
	SELECT * FROM pa_fact f JOIN pa_dim d ON f.dim_id = d.id;
SET LOCAL pg_plan_advice.advice = 'gather(f) no_gather(d)';
EXPLAIN (COSTS OFF, PLAN_ADVICE)
	SELECT * FROM pa_fact f JOIN pa_dim d ON f.dim_id = d.id;
SET LOCAL pg_plan_advice.advice = 'no_gather(f d)';
EXPLAIN (COSTS OFF, PLAN_ADVICE)
	SELECT * FROM pa_fact f JOIN pa_dim d ON f.dim_id = d.id;
SET LOCAL pg_plan_advice.advice = 'gather((f d)) no_gather(f)';
EXPLAIN (COSTS OFF, PLAN_ADVICE)
	SELECT * FROM pa_fact f JOIN pa_dim d ON f.dim_id = d.id;
COMMIT;

-- set operation arms are named setop_N; no advice for the set operation
EXPLAIN (COSTS OFF, PLAN_ADVICE)
	SELECT dim_id FROM pa_fact INTERSECT SELECT dim_id FROM pa_fact;
BEGIN;
SET LOCAL pg_plan_advice.advice = 'NO_GATHER(pa_fact@setop_1 pa_fact@setop_2)';
EXPLAIN (COSTS OFF, PLAN_ADVICE)
	SELECT dim_id FROM pa_fact INTERSECT SELECT dim_id FROM pa_fact;
SET LOCAL pg_plan_advice.advice = 'GATHER(unnamed_subquery) NO_GATHER(pa_fact pa_fact#2)';
EXPLAIN (COSTS OFF, PLAN_ADVICE)
	SELECT dim_id FROM pa_fact UNION ALL SELECT dim_id FROM pa_fact;
COMMIT;

-- scan advice per range table entry, and in a subquery by its plan name
CREATE TABLE pa_scan (a int primary key, b text)
	WITH (autovacuum_enabled = false);
INSERT INTO pa_scan SELECT g, 'some text ' || g FROM generate_series(1, 20000) g;
VACUUM ANALYZE pa_scan;
SET max_parallel_workers_per_gather = 0;
BEGIN;
SET LOCAL pg_plan_advice.advice = 'SEQ_SCAN(s#2)';
EXPLAIN (COSTS OFF, PLAN_ADVICE)
SELECT * FROM (generate_series(1,10) g LEFT JOIN pa_scan s ON g = s.a) x
    LEFT JOIN pa_scan s ON g = s.a;
SET LOCAL pg_plan_advice.advice = 'SEQ_SCAN(s@x)';
EXPLAIN (COSTS OFF, PLAN_ADVICE)
SELECT * FROM (SELECT * FROM pa_scan s WHERE a = 1 OFFSET 0) x;
COMMIT;

-- partitionwise joins
SET enable_partitionwise_join = true;
CREATE TABLE papt1 (id integer primary key, dim1 text, val1 int)
	PARTITION BY RANGE (id);
CREATE TABLE papt1a PARTITION OF papt1 FOR VALUES FROM (1) to (1001)
	WITH (autovacuum_enabled = false);
CREATE TABLE papt1b PARTITION OF papt1 FOR VALUES FROM (1001) to (2001)
	WITH (autovacuum_enabled = false);
CREATE TABLE papt1c PARTITION OF papt1 FOR VALUES FROM (2001) to (3001)
	WITH (autovacuum_enabled = false);
INSERT INTO papt1 (id, dim1, val1)
	SELECT g, 'some filler text ' || g, (g % 3) + 1
	  FROM generate_series(1,3000) g;
VACUUM ANALYZE papt1;
CREATE TABLE papt2 (id integer primary key, dim2 text, val2 int)
	PARTITION BY RANGE (id);
CREATE TABLE papt2a PARTITION OF papt2 FOR VALUES FROM (1) to (1001)
	WITH (autovacuum_enabled = false);
CREATE TABLE papt2b PARTITION OF papt2 FOR VALUES FROM (1001) to (2001)
	WITH (autovacuum_enabled = false);
CREATE TABLE papt2c PARTITION OF papt2 FOR VALUES FROM (2001) to (3001)
	WITH (autovacuum_enabled = false);
INSERT INTO papt2 (id, dim2, val2)
	SELECT g, 'some other text ' || g, (g % 5) + 1
	  FROM generate_series(1,3000,2) g;
VACUUM ANALYZE papt2;
CREATE TABLE papt3 (id integer primary key, dim3 text, val3 int)
	PARTITION BY RANGE (id);
CREATE TABLE papt3a PARTITION OF papt3 FOR VALUES FROM (1) to (1001)
	WITH (autovacuum_enabled = false);
CREATE TABLE papt3b PARTITION OF papt3 FOR VALUES FROM (1001) to (2001)
	WITH (autovacuum_enabled = false);
CREATE TABLE papt3c PARTITION OF papt3 FOR VALUES FROM (2001) to (3001)
	WITH (autovacuum_enabled = false);
INSERT INTO papt3 (id, dim3, val3)
	SELECT g, 'a third random text ' || g, (g % 7) + 1
	  FROM generate_series(1,3000,3) g;
VACUUM ANALYZE papt3;

EXPLAIN (PLAN_ADVICE, COSTS OFF)
SELECT * FROM papt1, papt2, papt3 WHERE papt1.id = papt2.id AND papt2.id = papt3.id
   AND val1 = 1 AND val2 = 1 AND val3 = 1;
BEGIN;
SET LOCAL pg_plan_advice.advice = 'PARTITIONWISE(papt1 papt2 papt3)';
EXPLAIN (PLAN_ADVICE, COSTS OFF)
SELECT * FROM papt1, papt2, papt3 WHERE papt1.id = papt2.id AND papt2.id = papt3.id
   AND val1 = 1 AND val2 = 1 AND val3 = 1;
SET LOCAL pg_plan_advice.advice = 'PARTITIONWISE((papt1 papt2) papt3)';
EXPLAIN (PLAN_ADVICE, COSTS OFF)
SELECT * FROM papt1, papt2, papt3 WHERE papt1.id = papt2.id AND papt2.id = papt3.id
   AND val1 = 1 AND val2 = 1 AND val3 = 1;
SET LOCAL pg_plan_advice.advice = 'PARTITIONWISE((papt1 papt2) (papt1 papt3))';
EXPLAIN (PLAN_ADVICE, COSTS OFF)
SELECT * FROM papt1, papt2, papt3 WHERE papt1.id = papt2.id AND papt2.id = papt3.id
   AND val1 = 1 AND val2 = 1 AND val3 = 1;
SET LOCAL pg_plan_advice.advice = 'PARTITIONWISE((papt1 papt3a))';
EXPLAIN (PLAN_ADVICE, COSTS OFF)
SELECT * FROM papt1, papt3a WHERE papt1.id = papt3a.id;
SET LOCAL pg_plan_advice.advice = 'JOIN_ORDER(papt3/public.papt3a papt2/public.papt2a papt1/public.papt1a)';
EXPLAIN (PLAN_ADVICE, COSTS OFF)
SELECT * FROM papt1, papt2, papt3 WHERE papt1.id = papt2.id AND papt2.id = papt3.id
   AND val1 = 1 AND val2 = 1 AND val3 = 1;
COMMIT;

-- a semi join whose RHS could be unique: its clause keeps the LHS member
-- first (reduce_unique_semijoins made it before the index paths)
CREATE TABLE pa_sj (id integer primary key, val1 integer)
	WITH (autovacuum_enabled = false);
INSERT INTO pa_sj SELECT g, g%10+1 FROM generate_series(1, 1000) g;
CREATE INDEX ON pa_sj (val1);
VACUUM ANALYZE pa_sj;
BEGIN;
SET LOCAL pg_plan_advice.advice = 'semijoin_unique(g)';
EXPLAIN (COSTS OFF, PLAN_ADVICE)
SELECT * FROM generate_series(1,1000) g WHERE g in (select val1 from pa_sj);
COMMIT;

-- a flattened UNION ALL's subquery members keep their entries
CREATE TABLE pa_ml (a int not null, b int not null) PARTITION BY LIST (a);
CREATE TABLE pa_ml1 PARTITION OF pa_ml FOR VALUES IN (1) PARTITION BY LIST (b);
CREATE TABLE pa_ml1_1 PARTITION OF pa_ml1 FOR VALUES IN (1);
CREATE TABLE pa_ml1_2 PARTITION OF pa_ml1 FOR VALUES IN (2);
CREATE TABLE pa_ml2 PARTITION OF pa_ml FOR VALUES IN (2);
EXPLAIN (PLAN_ADVICE, COSTS OFF)
SELECT * FROM pa_ml WHERE a = 1 UNION ALL SELECT * FROM pa_ml;

-- ORDER BY over a join sorts by the first target column of the key's
-- equivalence class
BEGIN;
SET LOCAL pg_plan_advice.advice = 'gather((f d))';
EXPLAIN (COSTS OFF)
	SELECT * FROM pa_fact f JOIN pa_dim d ON f.dim_id = d.id ORDER BY d.id;
SET LOCAL max_parallel_workers_per_gather = 0;
SET LOCAL enable_mergejoin = off;
EXPLAIN (COSTS OFF)
	SELECT * FROM pa_fact f JOIN pa_dim d ON f.dim_id = d.id ORDER BY d.id;
EXPLAIN (COSTS OFF)
	SELECT d.id, f.* FROM pa_fact f JOIN pa_dim d ON f.dim_id = d.id ORDER BY f.dim_id;
COMMIT;

-- UNION: a Gather over a Parallel Append of the arms; NO_GATHER on the
-- arms leaves a plain Append
EXPLAIN (COSTS OFF, PLAN_ADVICE)
	SELECT dim_id FROM pa_fact UNION SELECT dim_id FROM pa_fact;
BEGIN;
SET LOCAL pg_plan_advice.advice = 'NO_GATHER(pa_fact@setop_1 pa_fact@setop_2)';
EXPLAIN (COSTS OFF, PLAN_ADVICE)
	SELECT dim_id FROM pa_fact UNION SELECT dim_id FROM pa_fact;
COMMIT;

-- UNION ALL leaves over one subquery pull up: the subquery's table, or
-- the subquery itself as a member
EXPLAIN (COSTS OFF, PLAN_ADVICE)
SELECT * FROM (
	SELECT * FROM (SELECT dim_id FROM pa_fact OFFSET '0') x
	UNION ALL
	SELECT * FROM (SELECT dim_id FROM pa_fact OFFSET '0') y
) s;
BEGIN;
SET LOCAL pg_plan_advice.advice = 'NO_GATHER(pa_fact@x)';
EXPLAIN (COSTS OFF, PLAN_ADVICE)
SELECT * FROM (
	SELECT * FROM (SELECT dim_id FROM pa_fact OFFSET '0') x
	UNION ALL
	SELECT * FROM (SELECT dim_id FROM pa_fact OFFSET '0') y
) s;
COMMIT;
-- (no PLAN_ADVICE: stock keeps the pulled-up leaf's entry, numbering the
-- other unnamed_subquery#2)
EXPLAIN (COSTS OFF)
SELECT * FROM (
	SELECT * FROM (SELECT dim_id + 1 AS v FROM pa_fact) x
	UNION ALL
	SELECT * FROM (SELECT id FROM pa_dim WHERE id > 5) y
) s WHERE v < 10;

-- alternative subplans and MIN/MAX InitPlans: DO_NOT_SCAN picks one,
-- the discarded alternative is advised against
BEGIN;
SET LOCAL max_parallel_workers_per_gather = 0;
CREATE TABLE pa_alt1 (a int) WITH (autovacuum_enabled = false);
CREATE TABLE pa_alt2 (a int) WITH (autovacuum_enabled = false);
CREATE INDEX ON pa_alt2(a);
INSERT INTO pa_alt1 SELECT generate_series(1, 1000);
INSERT INTO pa_alt2 SELECT generate_series(1, 100000);
ANALYZE pa_alt1, pa_alt2;
EXPLAIN (COSTS OFF, PLAN_ADVICE)
SELECT * FROM pa_alt1
WHERE EXISTS (SELECT 1 FROM pa_alt2 WHERE pa_alt2.a = pa_alt1.a) OR pa_alt1.a < 0;
SET LOCAL pg_plan_advice.advice = 'DO_NOT_SCAN(pa_alt2@exists_to_any_1)';
EXPLAIN (COSTS OFF, PLAN_ADVICE)
SELECT * FROM pa_alt1
WHERE EXISTS (SELECT 1 FROM pa_alt2 WHERE pa_alt2.a = pa_alt1.a) OR pa_alt1.a < 0;
SET LOCAL pg_plan_advice.advice = '';
EXPLAIN (COSTS OFF, PLAN_ADVICE) SELECT min(a), max(a) FROM pa_alt2;
SET LOCAL pg_plan_advice.advice = 'DO_NOT_SCAN(pa_alt2@minmax_2)';
EXPLAIN (COSTS OFF, PLAN_ADVICE) SELECT min(a), max(a) FROM pa_alt2;
ROLLBACK;

-- pg_overexplain's range table: pruned partitions, subplans, elided
-- nodes, child appends, an INSERT's RESULT entry
LOAD 'pg_overexplain';
EXPLAIN (RANGE_TABLE, COSTS OFF) SELECT * FROM pa_ml WHERE a = 2;
EXPLAIN (RANGE_TABLE, COSTS OFF) SELECT * FROM pa_ml;
EXPLAIN (RANGE_TABLE, COSTS OFF)
SELECT * FROM pa_ml v, (SELECT * FROM pa_ml WHERE a = 2 OFFSET 0) sub;
EXPLAIN (RANGE_TABLE, COSTS OFF) SELECT * FROM (SELECT * FROM pa_ml OFFSET 0) ss;
EXPLAIN (RANGE_TABLE, COSTS OFF) INSERT INTO pa_ml VALUES (1, 1);
EXPLAIN (RANGE_TABLE, COSTS OFF)
SELECT * FROM pa_ml WHERE a = 1 UNION ALL SELECT * FROM pa_ml;
