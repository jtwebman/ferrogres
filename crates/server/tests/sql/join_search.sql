-- P1-338: the join search over many items. Below geqo_threshold the
-- exhaustive search (join_search_one_level) plans like stock; with geqo
-- off it does at 12 items too. Past geqo_threshold a beam search stands in
-- for GEQO (plans may differ: DEVIATIONS.md), past 63 items the FROM order.
create table js_d1 (id int primary key, v int) with (autovacuum_enabled = off);
insert into js_d1 select g, g % 10 from generate_series(1, 20) g;
create table js_d2 (id int primary key, v int) with (autovacuum_enabled = off);
insert into js_d2 select g, g % 10 from generate_series(1, 40) g;
create table js_d3 (id int primary key, v int) with (autovacuum_enabled = off);
insert into js_d3 select g, g % 10 from generate_series(1, 60) g;
create table js_d4 (id int primary key, v int) with (autovacuum_enabled = off);
insert into js_d4 select g, g % 10 from generate_series(1, 80) g;
create table js_d5 (id int primary key, v int) with (autovacuum_enabled = off);
insert into js_d5 select g, g % 10 from generate_series(1, 100) g;
create table js_d6 (id int primary key, v int) with (autovacuum_enabled = off);
insert into js_d6 select g, g % 10 from generate_series(1, 120) g;
create table js_d7 (id int primary key, v int) with (autovacuum_enabled = off);
insert into js_d7 select g, g % 10 from generate_series(1, 140) g;
create table js_d8 (id int primary key, v int) with (autovacuum_enabled = off);
insert into js_d8 select g, g % 10 from generate_series(1, 160) g;
create table js_d9 (id int primary key, v int) with (autovacuum_enabled = off);
insert into js_d9 select g, g % 10 from generate_series(1, 180) g;
create table js_d10 (id int primary key, v int) with (autovacuum_enabled = off);
insert into js_d10 select g, g % 10 from generate_series(1, 200) g;
create table js_d11 (id int primary key, v int) with (autovacuum_enabled = off);
insert into js_d11 select g, g % 10 from generate_series(1, 220) g;
create table js_f (id int primary key, k1 int, k2 int, k3 int, k4 int, k5 int, k6 int, k7 int, k8 int, k9 int, k10 int, k11 int) with (autovacuum_enabled = off);
insert into js_f select g, g % 20, g % 40, g % 60, g % 80, g % 100, g % 120, g % 140, g % 160, g % 180, g % 200, g % 220 from generate_series(1, 3000) g;
create index on js_f (k1);
create index on js_f (k2);
create index on js_f (k3);
create index on js_f (k4);
create index on js_f (k5);
create index on js_f (k6);
create index on js_f (k7);
create index on js_f (k8);
create index on js_f (k9);
create index on js_f (k10);
create index on js_f (k11);
vacuum analyze;
-- end setup
-- a 10-table star (exhaustive search)
explain (costs off)
select count(*) from js_f, js_d1, js_d2, js_d3, js_d4, js_d5, js_d6, js_d7, js_d8, js_d9
  where js_f.k1 = js_d1.id and js_f.k2 = js_d2.id and js_f.k3 = js_d3.id and js_f.k4 = js_d4.id and js_f.k5 = js_d5.id and js_f.k6 = js_d6.id and js_f.k7 = js_d7.id and js_f.k8 = js_d8.id and js_f.k9 = js_d9.id and js_d1.v < 2 and js_d2.v < 3 and js_d3.v < 4 and js_d4.v < 5 and js_d5.v < 6 and js_d6.v < 7 and js_d7.v < 8 and js_d8.v < 9 and js_d9.v < 1;
select count(*) from js_f, js_d1, js_d2, js_d3, js_d4, js_d5, js_d6, js_d7, js_d8, js_d9
  where js_f.k1 = js_d1.id and js_f.k2 = js_d2.id and js_f.k3 = js_d3.id and js_f.k4 = js_d4.id and js_f.k5 = js_d5.id and js_f.k6 = js_d6.id and js_f.k7 = js_d7.id and js_f.k8 = js_d8.id and js_f.k9 = js_d9.id and js_d1.v < 2 and js_d2.v < 3 and js_d3.v < 4 and js_d4.v < 5 and js_d5.v < 6 and js_d6.v < 7 and js_d7.v < 8 and js_d8.v < 9 and js_d9.v < 1;
-- an 11-table snowflake
explain (costs off)
select count(*) from js_f, js_d1, js_d2, js_d3, js_d4, js_d5, js_d6, js_d7, js_d8, js_d9, js_d10
  where js_f.k1 = js_d1.id and js_f.k2 = js_d2.id and js_f.k3 = js_d3.id and js_f.k4 = js_d4.id and js_f.k5 = js_d5.id and js_d1.v = js_d6.id and js_d2.v = js_d7.id and js_d3.v = js_d8.id and js_d4.v = js_d9.id and js_d5.v = js_d10.id and js_d1.v < 3;
select count(*) from js_f, js_d1, js_d2, js_d3, js_d4, js_d5, js_d6, js_d7, js_d8, js_d9, js_d10
  where js_f.k1 = js_d1.id and js_f.k2 = js_d2.id and js_f.k3 = js_d3.id and js_f.k4 = js_d4.id and js_f.k5 = js_d5.id and js_d1.v = js_d6.id and js_d2.v = js_d7.id and js_d3.v = js_d8.id and js_d4.v = js_d9.id and js_d5.v = js_d10.id and js_d1.v < 3;
-- a 12-table chain, exhaustive with geqo off
set geqo = off;
explain (costs off)
select count(*) from js_f, js_d1, js_d2, js_d3, js_d4, js_d5, js_d6, js_d7, js_d8, js_d9, js_d10, js_d11
  where js_f.k1 = js_d1.id and js_d1.v = js_d2.id and js_d2.v = js_d3.id and js_d3.v = js_d4.id and js_d4.v = js_d5.id and js_d5.v = js_d6.id and js_d6.v = js_d7.id and js_d7.v = js_d8.id and js_d8.v = js_d9.id and js_d9.v = js_d10.id and js_d10.v = js_d11.id;
select count(*) from js_f, js_d1, js_d2, js_d3, js_d4, js_d5, js_d6, js_d7, js_d8, js_d9, js_d10, js_d11
  where js_f.k1 = js_d1.id and js_d1.v = js_d2.id and js_d2.v = js_d3.id and js_d3.v = js_d4.id and js_d4.v = js_d5.id and js_d5.v = js_d6.id and js_d6.v = js_d7.id and js_d7.v = js_d8.id and js_d8.v = js_d9.id and js_d9.v = js_d10.id and js_d10.v = js_d11.id;
reset geqo;
-- GEQO's stand-in on a small problem keeps every join relation
set geqo_threshold = 2;
explain (costs off)
select count(*) from js_f, js_d1, js_d2, js_d3
  where js_f.k1 = js_d1.id and js_f.k2 = js_d2.id and js_f.k3 = js_d3.id and js_d1.v < 2 and js_d2.v < 3 and js_d3.v < 4;
select count(*) from js_f, js_d1, js_d2, js_d3
  where js_f.k1 = js_d1.id and js_f.k2 = js_d2.id and js_f.k3 = js_d3.id and js_d1.v < 2 and js_d2.v < 3 and js_d3.v < 4;
reset geqo_threshold;
-- past geqo_threshold (results only: stock's GEQO plan is its own)
select count(*) from js_f, js_d1, js_d2, js_d3, js_d4, js_d5, js_d6, js_d7, js_d8, js_d9, js_d10, js_d11
  where js_f.k1 = js_d1.id and js_f.k2 = js_d2.id and js_f.k3 = js_d3.id and js_f.k4 = js_d4.id and js_f.k5 = js_d5.id and js_f.k6 = js_d6.id and js_f.k7 = js_d7.id and js_f.k8 = js_d8.id and js_f.k9 = js_d9.id and js_f.k10 = js_d10.id and js_f.k11 = js_d11.id and js_d1.v < 2 and js_d2.v < 3 and js_d3.v < 4 and js_d4.v < 5 and js_d5.v < 6 and js_d6.v < 7 and js_d7.v < 8 and js_d8.v < 9 and js_d9.v < 1 and js_d10.v < 2 and js_d11.v < 3;
-- 33 items (the beam search)
create table js_t (x int) with (autovacuum_enabled = off);
insert into js_t values (1), (2);
analyze js_t;
select count(*) from js_t a1, js_t a2, js_t a3, js_t a4, js_t a5, js_t a6, js_t a7, js_t a8, js_t a9, js_t a10, js_t a11, js_t a12, js_t a13, js_t a14, js_t a15, js_t a16, js_t a17, js_t a18, js_t a19, js_t a20, js_t a21, js_t a22, js_t a23, js_t a24, js_t a25, js_t a26, js_t a27, js_t a28, js_t a29, js_t a30, js_t a31, js_t a32, js_t a33
  where a1.x = a2.x and a2.x = a3.x and a3.x = a4.x and a4.x = a5.x and a5.x = a6.x and a6.x = a7.x and a7.x = a8.x and a8.x = a9.x and a9.x = a10.x and a10.x = a11.x and a11.x = a12.x and a12.x = a13.x and a13.x = a14.x and a14.x = a15.x and a15.x = a16.x and a16.x = a17.x and a17.x = a18.x and a18.x = a19.x and a19.x = a20.x and a20.x = a21.x and a21.x = a22.x and a22.x = a23.x and a23.x = a24.x and a24.x = a25.x and a25.x = a26.x and a26.x = a27.x and a27.x = a28.x and a28.x = a29.x and a29.x = a30.x and a30.x = a31.x and a31.x = a32.x and a32.x = a33.x and a2.x is not null;
