-- P8-15: planner integration on the extension API (test_planner) against
-- stock (regress.so's test_support_func, eqsel); setups in
-- test_planner_setup*.sql.
CREATE TABLE tp (a int, b int, c int);
INSERT INTO tp SELECT g, g % 10, CASE WHEN g % 100 = 0 THEN NULL ELSE g % 500 END
    FROM generate_series(1, 10000) g;
ANALYZE tp;

-- restriction estimator from the column's statistics
EXPLAIN SELECT * FROM tp WHERE b === 3;
EXPLAIN SELECT * FROM tp WHERE 3 === b;
EXPLAIN SELECT * FROM tp WHERE b === 30;
EXPLAIN SELECT * FROM tp WHERE c === 7;
EXPLAIN SELECT * FROM tp WHERE a === 7;

-- support function: selectivity, cost
CREATE FUNCTION my_int_eq(int, int) RETURNS bool
    LANGUAGE internal STRICT IMMUTABLE PARALLEL SAFE AS $$int4eq$$;
EXPLAIN SELECT * FROM tp WHERE my_int_eq(b, 3);
ALTER FUNCTION my_int_eq(int, int) SUPPORT test_support_func;
EXPLAIN SELECT * FROM tp WHERE my_int_eq(b, 3);
EXPLAIN SELECT * FROM tp WHERE my_int_eq(a, 42);
EXPLAIN SELECT my_int_eq(a, b) FROM tp;
EXPLAIN (COSTS OFF) SELECT * FROM tp x JOIN tp y ON x.a = y.a WHERE my_int_eq(x.b, 3);

-- support function: rows
CREATE FUNCTION my_gen_series(int, int) RETURNS SETOF integer
    LANGUAGE internal STRICT IMMUTABLE PARALLEL SAFE
    AS $$generate_series_int4$$ SUPPORT test_support_func;
EXPLAIN SELECT * FROM my_gen_series(1, 1000);
EXPLAIN SELECT * FROM my_gen_series(1, 10);
EXPLAIN (COSTS OFF) SELECT * FROM tp a JOIN my_gen_series(1, 1000) g ON a.a = g;
EXPLAIN (COSTS OFF) SELECT * FROM tp a JOIN my_gen_series(1, 10) g ON a.a = g;
