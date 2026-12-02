-- P1-98: TOAST reads in the creating transaction.
begin;
create table sb_t(x text);
insert into sb_t values (repeat('x', 100000));
select length(x) from sb_t;
select pg_column_size(x) > 0, pg_column_compression(x) from sb_t;
commit;
create table sb_u(x text, y int);
insert into sb_u values ((select string_agg(md5(i::text), '') from generate_series(1,200) i), 1), ('short', 2);
select pg_column_size(x), pg_column_compression(x), pg_column_size(y), pg_column_size(1::int8) from sb_u order by y;
select pg_column_toast_chunk_id(y) is null, pg_column_toast_chunk_id(x) is null from sb_u where y = 2;
select pg_column_size('abc'::text), pg_column_size(''::text), pg_column_size(null::text);
-- bit-string constants
select B'1010', X'1F', B'', X'';
select B'1010'::bit(8), B'1010'::varbit, X'1F'::bit(4), B'101'::bit(3);
select pg_typeof(B'1010'), pg_typeof(X'1F');
create table sb_b(a bit(4) default B'1010', b varbit default X'FF', c int);
insert into sb_b(c) values (1);
select * from sb_b;
select B'11' || B'01', B'1100' & B'1010';
-- EXPLAIN of a SRF without FROM
explain (costs off) select generate_series(1,3);
explain (verbose, costs off) select generate_series(1,3), 1;
explain (verbose, costs off) select generate_series(1,3) + 1;
explain (costs off) select generate_series(1,3) where false;
explain (verbose, costs off) select generate_series(1,3), generate_series(1,2);
select generate_series(1,3) where false;
select generate_series(1,3), generate_series(1,2);
