create temp table t1 (a integer primary key, b text);
create temp table t2 (a integer primary key, b integer references t1);
create rule r1 as on delete to t1 do delete from t2 where t2.b = old.a;
explain (costs off) delete from t1 where a = 1;
-- FK referencing a partition of the table being attached: in use
CREATE TABLE fk_partitioned_pk_6 (a int PRIMARY KEY) PARTITION BY list (a);
CREATE TABLE fk_partitioned_pk_61 PARTITION OF fk_partitioned_pk_6 FOR VALUES IN (1);
CREATE TABLE fk_partitioned_fk_6 (a int REFERENCES fk_partitioned_pk_61) PARTITION BY LIST (a);
ALTER TABLE fk_partitioned_fk_6 ATTACH PARTITION fk_partitioned_pk_6 FOR VALUES IN (1);
DROP TABLE fk_partitioned_pk_6, fk_partitioned_fk_6;
-- NullTest reduction in index expressions and predicates; expression index statistics
CREATE TABLE pred_tab (a int, b int NOT NULL, c int NOT NULL);
INSERT INTO pred_tab SELECT i, i, i FROM generate_series(1, 1000) i;
CREATE INDEX pred_tab_exprs_idx ON pred_tab ((a < 5 AND b IS NOT NULL AND c IS NOT NULL));
CREATE INDEX pred_tab_pred_idx ON pred_tab (a) WHERE b IS NOT NULL AND c IS NOT NULL;
ANALYZE pred_tab;
EXPLAIN (COSTS OFF) SELECT * FROM pred_tab WHERE (a < 5 AND b IS NOT NULL AND c IS NOT NULL) IS TRUE;
SELECT * FROM pred_tab WHERE (a < 5 AND b IS NOT NULL AND c IS NOT NULL) IS TRUE;
EXPLAIN (COSTS OFF) SELECT * FROM pred_tab WHERE a < 3 AND b IS NOT NULL AND c IS NOT NULL;
SELECT * FROM pred_tab WHERE a < 3 AND b IS NOT NULL AND c IS NOT NULL;
DROP TABLE pred_tab;
-- plpgsql: RETURN of a row expression needs exact column types
create type sw_compostype as (x int, y varchar);
create or replace function sw_compos() returns sw_compostype as $$
begin
  return (1, 'hello');
end;
$$ language plpgsql;
select sw_compos();
create or replace function sw_compos2() returns sw_compostype as $$
begin
  return (1, 'hello'::varchar);
end;
$$ language plpgsql;
select sw_compos2();
create or replace function sw_compos3() returns sw_compostype as $$
begin
  return (1, 'hello')::sw_compostype;
end;
$$ language plpgsql;
select sw_compos3();
drop function sw_compos();
drop function sw_compos2();
drop function sw_compos3();
drop type sw_compostype;
-- to_json() uses a SQL-language cast function; EXECUTE is checked
CREATE USER regress_sw_u4;
CREATE TYPE priv_testenum1 AS ENUM ('a');
CREATE FUNCTION priv_testenum1_to_json(priv_testenum1) RETURNS json
  LANGUAGE sql IMMUTABLE AS $$ SELECT to_json($1::text) $$;
CREATE CAST (priv_testenum1 AS json) WITH FUNCTION priv_testenum1_to_json(priv_testenum1);
REVOKE ALL ON FUNCTION priv_testenum1_to_json(priv_testenum1) FROM PUBLIC;
SELECT to_json('a'::priv_testenum1); -- superuser, succeed
SET SESSION AUTHORIZATION regress_sw_u4;
SELECT to_json('a'::priv_testenum1); -- other user, fail
SELECT to_jsonb('a'::priv_testenum1); -- other user, fail
RESET SESSION AUTHORIZATION;
SELECT to_jsonb('a'::priv_testenum1);
DROP CAST (priv_testenum1 AS json);
DROP FUNCTION priv_testenum1_to_json(priv_testenum1);
DROP TYPE priv_testenum1;
DROP USER regress_sw_u4;
