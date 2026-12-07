-- contrib/amcheck/t/004_verify_nbtree_unique.pl: opclasses whose comparison
-- function is swapped in pg_amproc for one that breaks the item order or
-- hides a duplicate (bodies inlined, no nested calls: ferrogres evaluates SQL
-- support functions by inlining). Stock caches the support function in the
-- relcache, so reconnect after each pg_amproc change.
\set VERBOSITY terse
create extension if not exists amcheck;
create function ok_cmp1 (int4, int4) returns int language sql as
$$ select case when $1 < $2 then -1 when $1 > $2 then 1 else 0 end; $$;
create function bad_cmp1 (int4, int4) returns int language sql as
$$ select case when ($1 = 768 and $2 = 769) or ($1 = 769 and $2 = 768) then 0
   when $1 < $2 then -1 when $1 > $2 then 1 else 0 end; $$;
create function ok_cmp2 (int4, int4) returns int language sql as
$$ select case when $1 < $2 then -1 when $1 > $2 then 1 else 0 end; $$;
create function bad_cmp2 (int4, int4) returns int language sql as
$$ select case when $1 = $2 and $1 = 400 then -1
   when $1 < $2 then -1 when $1 > $2 then 1 else 0 end; $$;
create function ok_cmp3 (int4, int4) returns int language sql as
$$ select case when $1 < $2 then -1 when $1 > $2 then 1 else 0 end; $$;
create function bad_cmp3 (int4, int4) returns int language sql as
$$ select case when $1 = $2 and $1 = 400 then -1
   when $1 < $2 then -1 when $1 > $2 then 1 else 0 end; $$;
create operator class int4_custom_ops1 for type int4 using btree as
    operator 1 < (int4, int4), operator 2 <= (int4, int4),
    operator 3 = (int4, int4), operator 4 >= (int4, int4),
    operator 5 > (int4, int4), function 1 ok_cmp1(int4, int4);
create operator class int4_custom_ops2 for type int4 using btree as
    operator 1 < (int4, int4), operator 2 <= (int4, int4),
    operator 3 = (int4, int4), operator 4 >= (int4, int4),
    operator 5 > (int4, int4), function 1 bad_cmp2(int4, int4);
create operator class int4_custom_ops3 for type int4 using btree as
    operator 1 < (int4, int4), operator 2 <= (int4, int4),
    operator 3 = (int4, int4), operator 4 >= (int4, int4),
    operator 5 > (int4, int4), function 1 bad_cmp3(int4, int4);
create table bttest_unique1 (i int4);
insert into bttest_unique1 select * from generate_series(1, 1024) gs;
create unique index bttest_unique_idx1 on bttest_unique1
    using btree (i int4_custom_ops1) with (deduplicate_items = off);
-- (indexes built by inserts: a build's sort orders the two 400s by the
-- sort algorithm, which differs from stock's, as bad_cmp2 calls each less)
create table bttest_unique2 (i int4);
create unique index bttest_unique_idx2 on bttest_unique2
    using btree (i int4_custom_ops2) with (deduplicate_items = off);
insert into bttest_unique2 select * from generate_series(1, 400) gs;
insert into bttest_unique2 select * from generate_series(400, 1024) gs;
create table bttest_unique3 (i int4);
create unique index bttest_unique_idx3 on bttest_unique3
    using btree (i int4_custom_ops3) with (deduplicate_items = on);
insert into bttest_unique3 select * from bttest_unique2;
select bt_index_check('bttest_unique_idx1', true, true);
select bt_index_parent_check('bttest_unique_idx1', true, true, true);
update pg_catalog.pg_amproc set amproc = 'bad_cmp1'::regproc
    where amproc = 'ok_cmp1'::regproc;
\c
select bt_index_check('bttest_unique_idx1', true, true);
select bt_index_parent_check('bttest_unique_idx1', false, false, true);
select bt_index_check('bttest_unique_idx2', true, true);
update pg_catalog.pg_amproc set amproc = 'ok_cmp2'::regproc
    where amproc = 'bad_cmp2'::regproc;
\c
select bt_index_check('bttest_unique_idx2', true, true);
select bt_index_check('bttest_unique_idx3', true, true);
delete from bttest_unique3 where 380 <= i and i <= 420;
insert into bttest_unique3 (select * from generate_series(380, 420));
insert into bttest_unique3 values (400);
delete from bttest_unique3 where 380 <= i and i <= 420;
insert into bttest_unique3 (select * from generate_series(380, 420));
insert into bttest_unique3 values (400);
delete from bttest_unique3 where 380 <= i and i <= 420;
insert into bttest_unique3 (select * from generate_series(380, 420));
insert into bttest_unique3 values (400);
update pg_catalog.pg_amproc set amproc = 'ok_cmp3'::regproc
    where amproc = 'bad_cmp3'::regproc;
\c
select bt_index_check('bttest_unique_idx3', true, true);
select bt_index_parent_check('bttest_unique_idx3', true, true, true);
