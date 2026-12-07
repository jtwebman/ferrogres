-- Relations for the amcheck corruption test (amcheck_corruption in
-- stock.rs): the test stops the server, damages one page of each relation
-- in its own way and runs amcheck_corrupt_check.sql again.
create extension if not exists amcheck;
create table ac_t (i int4, t text);
alter table ac_t set (autovacuum_enabled = false);
insert into ac_t select g, 'v' || g from generate_series(1, 10000) g;
-- one index per kind of damage
create index ac_ok on ac_t (i);
create index ac_order on ac_t (i);
create index ac_hikey on ac_t (i);
create index ac_lplen on ac_t (i);
create index ac_zero on ac_t (i);
create index ac_sib on ac_t (i);
create index ac_dead on ac_t (i);
create index ac_down on ac_t (i);
create index ac_level on ac_t (i);
create index ac_text on ac_t (t) include (i);
create index ac_post on ac_t ((i % 10));
checkpoint;
