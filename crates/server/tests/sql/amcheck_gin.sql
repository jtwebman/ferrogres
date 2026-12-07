-- GIN indexes for amcheck_gin_check.sql to find damaged
-- (contrib/amcheck/t/006_verify_gin.pl). The filler is md5 hex, which
-- doesn't compress, in place of the TAP test's random strings.
create function ag_fill(c text) returns text[] language sql
  return ('{' || c || (select substr(string_agg(md5(c || g), ''), 1, 1900)
                       from generate_series(1, 60) g) || '}')::text[];
create table ag_leaf_t (a text[]);
insert into ag_leaf_t values ('{aaaaa,bbbbb}');
create index ag_leaf on ag_leaf_t using gin (a);
create table ag_inner_t (a text[]);
insert into ag_inner_t values (ag_fill('pppppppppp'));
insert into ag_inner_t values (ag_fill('qqqqqqqqqq'));
insert into ag_inner_t values (ag_fill('rrrrrrrrrr'));
insert into ag_inner_t values (ag_fill('ssssssssss'));
insert into ag_inner_t values (ag_fill('tttttttttt'));
insert into ag_inner_t values (ag_fill('uuuuuuuuuu'));
insert into ag_inner_t values (ag_fill('vvvvvvvvvv'));
insert into ag_inner_t values (ag_fill('wwwwwwwwww'));
create index ag_inner on ag_inner_t using gin (a);
create table ag_cols_t (a text[], b text[]);
insert into ag_cols_t values ('{aaa}', '{bbb}');
create index ag_cols on ag_cols_t using gin (a, b);
create table ag_key_t (a text[]);
insert into ag_key_t values (ag_fill('llllllllll'));
insert into ag_key_t values (ag_fill('mmmmmmmmmm'));
insert into ag_key_t values (ag_fill('nnnnnnnnnn'));
insert into ag_key_t values (ag_fill('xxxxxxxxxx'));
insert into ag_key_t values (ag_fill('yyyyyyyyyy'));
create index ag_pkey on ag_key_t using gin (a);
create index ag_ckey on ag_key_t using gin (a);
create table ag_post_t (a text[]);
insert into ag_post_t select '{aaaaa}' from generate_series(1, 10000);
create index ag_post on ag_post_t using gin (a);
-- more damage of our own
create index ag_zero on ag_key_t using gin (a);
create index ag_size on ag_leaf_t using gin (a);
create index ag_tid on ag_leaf_t using gin (a);
create index ag_pdl on ag_post_t using gin (a);
create index ag_del on ag_inner_t using gin (a);
checkpoint;
