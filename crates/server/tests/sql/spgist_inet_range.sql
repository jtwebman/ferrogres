-- P4-4b: SP-GiST inet_ops and range_ops. Builds, inserts (picksplit, family
-- split, prefix split), every strategy as an index scan, bitmap scan and
-- index-only scan, compared with seq scans, and the plans. No page counts:
-- stock picks a random node of an allTheSame inner tuple.

create table si (id int4, i inet, c cidr) with (autovacuum_enabled = off);
insert into si select g, (((g * 7919) % 200 + 1) || '.' || ((g * 31) % 250) || '.' || (g % 17) || '.' || (g % 251))::inet,
    (((g * 13) % 100 + 1) || '.' || (g % 7) || '.0.0/' || (8 + g % 17))::cidr
  from generate_series(1, 3000) g;
insert into si select 3000 + g, (case when g % 3 = 0 then '::ffff:' || g else '2001:db8:' || to_hex(g % 50) || '::' || to_hex(g) end)::inet,
    ('2001:db8:' || to_hex(g % 9) || '::/' || (32 + g % 40))::cidr
  from generate_series(1, 600) g;
insert into si select 4000 + g, ('10.1.' || g || '.0/' || (16 + g % 12))::inet, null from generate_series(1, 100) g;
insert into si values (5000, null, null);
create index si_i on si using spgist (i);
create index si_c on si using spgist (c);
vacuum si;

create table sr (id int4, ir int4range, dr daterange, nr numrange) with (autovacuum_enabled = off);
insert into sr select g, int4range(g, g + 10), daterange(date '2020-01-01' + g, date '2020-01-01' + g + g % 40),
    numrange(g::numeric / 3, g::numeric / 3 + (g % 11), '(]')
  from generate_series(1, 2000) g;
insert into sr select 2000 + g, 'empty', 'empty', 'empty' from generate_series(1, 300) g;
insert into sr select 3000 + g, int4range(g, g + 10000), daterange(date '2019-01-01', null), numrange(null, g::numeric)
  from generate_series(1, 500) g;
insert into sr select 4000 + g, int4range(null, g * 10, '(]'), daterange(null, date '2020-03-01' + g), numrange(g::numeric, null)
  from generate_series(1, 100) g;
insert into sr select 5000 + g, int4range(g * 10, null, '(]'), null, null from generate_series(1, 100) g;
insert into sr values (6000, null, null, null);
create index sr_i on sr using spgist (ir);
create index sr_d on sr using spgist (dr);
create index sr_n on sr using spgist (nr);
vacuum sr;

-- inet: plans
set enable_seqscan = off;
set enable_indexscan = on;
set enable_bitmapscan = off;
explain (costs off) select * from si where i << '10.0.0.0/8'::cidr;
explain (costs off) select i from si where i >>= '10.1.5.0/24'::inet;
explain (costs off) select * from si where c = '10.1.0.0/16'::cidr;
explain (costs off) select * from si where i && '10.1.0.0/16'::inet;
set enable_indexscan = off;
set enable_bitmapscan = on;
explain (costs off) select * from si where i <<= '10.1.0.0/16'::inet;
reset enable_indexscan;
reset enable_bitmapscan;
reset enable_seqscan;

-- inet: each strategy through the index, then the same query on a seq scan
create function si_check(op text, arg text, col text default 'i') returns text language plpgsql as $$
declare a bigint; b bigint; q text;
begin
  q := format('select count(*), coalesce(sum(id), 0) from si where %I %s %L', col, op, arg);
  set local enable_seqscan = off; set local enable_indexscan = on; set local enable_bitmapscan = off;
  execute q into a, b;
  set local enable_seqscan = on; set local enable_indexscan = off; set local enable_bitmapscan = off;
  declare c bigint; d bigint; begin
    execute q into c, d;
    return format('%s %s %s: %s/%s %s', col, op, arg, a, b, case when (a, b) = (c, d) then 'ok' else 'MISMATCH ' || c || '/' || d end);
  end;
end $$;

select si_check(op, arg)
  from unnest(array['<<', '<<=', '>>', '>>=', '&&', '=', '<>', '<', '<=', '>', '>=']) op,
       unnest(array['10.0.0.0/8', '10.1.5.0/24', '10.1.5.7', '10.1.5.7/32', '100.5.0.0/16', '0.0.0.0/0',
                    '::/0', '2001:db8::/32', '2001:db8:3::/48', '::ffff:3', '192.168.1.1/24', '200.0.0.0/7']) arg
  order by 1;
select si_check(op, arg, 'c')
  from unnest(array['<<', '<<=', '>>', '>>=', '&&', '=', '<>', '<', '<=', '>', '>=']) op,
       unnest(array['10.1.0.0/16', '14.0.0.0/8', '2001:db8::/32', '2001:db8:3::/48', '0.0.0.0/0', '::/0']) arg
  order by 1;

-- inet: ordered output (index-only scan returns the stored values)
set enable_seqscan = off;
set enable_bitmapscan = off;
select i from si where i <<= '10.1.0.0/16'::inet order by i limit 20;
select c from si where c >>= '14.0.0.0/8'::cidr order by c limit 20;
select count(*) from si where i >= '10.1.5.0/24' and i < '10.1.9.0/24';
reset enable_seqscan;
reset enable_bitmapscan;

-- inet: insert after build, delete, vacuum, reindex
insert into si select 7000 + g, ('10.1.' || (g % 100) || '.' || g)::inet, ('10.' || g || '.0.0/16')::cidr from generate_series(1, 200) g;
select si_check('<<', '10.1.0.0/16');
select si_check('>>=', '10.1.5.0/24');
delete from si where id % 3 = 0;
vacuum si;
select si_check('<<=', '10.0.0.0/8');
select si_check('&&', '10.1.5.0/24', 'c');
reindex index si_i;
select si_check('<<', '10.1.0.0/16');
select si_check('<>', '10.1.5.7');

-- ranges: plans
set enable_seqscan = off;
set enable_bitmapscan = off;
explain (costs off) select * from sr where ir -|- int4range(100, 500);
explain (costs off) select ir from sr where ir @> 10;
explain (costs off) select * from sr where dr <@ daterange('2020-01-01', '2020-06-01');
explain (costs off) select * from sr where nr = numrange(1, 5);
reset enable_seqscan;
reset enable_bitmapscan;

create function sr_check(col text, op text, arg text, typ text) returns text language plpgsql as $$
declare a bigint; b bigint; c bigint; d bigint; q text;
begin
  q := format('select count(*), coalesce(sum(id), 0) from sr where %I %s %L::%s', col, op, arg, typ);
  set local enable_seqscan = off; set local enable_indexscan = on; set local enable_bitmapscan = off;
  execute q into a, b;
  set local enable_seqscan = on; set local enable_indexscan = off;
  execute q into c, d;
  return format('%s %s %s: %s/%s %s', col, op, arg, a, b, case when (a, b) = (c, d) then 'ok' else 'MISMATCH ' || c || '/' || d end);
end $$;

select sr_check('ir', op, arg, 'int4range')
  from unnest(array['<<', '&<', '&&', '&>', '>>', '-|-', '@>', '<@', '=']) op,
       unnest(array['empty', '[10,20)', '[1,10)', '[20,30)', '[100,500)', '(,100)', '[50,)', '(,)', '[10,20]', '[3000,3010)']) arg
  order by 1;
select sr_check('dr', op, arg, 'daterange')
  from unnest(array['<<', '&<', '&&', '&>', '>>', '-|-', '@>', '<@', '=']) op,
       unnest(array['empty', '[2020-01-10,2020-02-10)', '[2020-03-01,2020-03-02)', '(,2020-01-01)', '[2020-05-01,)', '(,)']) arg
  order by 1;
select sr_check('nr', op, arg, 'numrange')
  from unnest(array['<<', '&<', '&&', '&>', '>>', '-|-', '@>', '<@', '=']) op,
       unnest(array['empty', '[1,5)', '(1,5]', '(,3)', '[300,)', '(,)', '[2.5,2.5]']) arg
  order by 1;
select sr_check('ir', '@>', '10', 'int4');
select sr_check('ir', '@>', '1500', 'int4');
select sr_check('dr', '@>', '2020-02-01', 'date');
select sr_check('nr', '@>', '100.5', 'numeric');

-- ranges: index-only scans, ordered
set enable_seqscan = off;
set enable_bitmapscan = off;
select ir from sr where ir && int4range(100, 105) order by ir limit 20;
select dr from sr where dr @> date '2020-02-01' order by dr limit 10;
select count(*) from sr where ir @> 'empty'::int4range;
select count(*) from sr where ir is null;
reset enable_seqscan;
reset enable_bitmapscan;

-- ranges: insert after build, delete, vacuum, reindex
insert into sr select 8000 + g, int4range(g * 3, g * 3 + 5), null, numrange(g, g + 1) from generate_series(1, 300) g;
select sr_check('ir', '-|-', '[100,500)', 'int4range');
select sr_check('ir', '&&', '[100,500)', 'int4range');
delete from sr where id % 4 = 0;
vacuum sr;
select sr_check('ir', '<@', '[100,500)', 'int4range');
select sr_check('nr', '&&', '[10,20)', 'numrange');
reindex index sr_i;
select sr_check('ir', '=', '[10,20)', 'int4range');
truncate sr;
insert into sr values (1, int4range(1, 2), null, null), (2, 'empty', null, null);
select sr_check('ir', '@>', 'empty', 'int4range');
select sr_check('ir', '=', '[1,2)', 'int4range');

drop table si, sr;

-- planner support: network subset operators as btree index conditions
create table inet_bt (i inet);
insert into inet_bt select ('10.' || a || '.' || b || '.1')::inet from generate_series(0,9) a, generate_series(0,9) b;
insert into inet_bt values ('10.1.0.0/16'), ('10.1.1.0/24'), ('::1');
create index inet_bt_i on inet_bt (i);
vacuum analyze inet_bt;
set enable_seqscan = off;
explain (costs off) select * from inet_bt where i << '10.1.0.0/16'::cidr order by i;
select * from inet_bt where i << '10.1.0.0/16'::cidr order by i;
explain (costs off) select * from inet_bt where i <<= '10.1.0.0/16'::inet order by i;
select * from inet_bt where i <<= '10.1.0.0/16'::inet order by i;
explain (costs off) select * from inet_bt where '10.1.1.0/24'::inet >> i;
reset enable_seqscan;

-- planner support: elem <@ range with a constant range
explain (verbose, costs off) select current_date <@ daterange 'empty';
explain (verbose, costs off) select current_date <@ daterange(NULL, NULL);
explain (verbose, costs off) select current_date <@ daterange('2000-01-01', NULL, '[)');
explain (verbose, costs off) select daterange('2002-09-25'::date, 'Infinity', '[]') @> current_date;
explain (verbose, costs off) select clock_timestamp() <@ tstzrange('2024-01-20 00:00', '2024-01-21 00:00');
explain (costs off) select * from generate_series(1,10) g where g <@ int4range(3, 6);

-- CREATE TYPE AS RANGE needs USAGE on the subtype
create role regress_rsub;
create type rsub_t as enum ('a', 'b');
revoke usage on type rsub_t from public;
set role regress_rsub;
create type rsub_r as range (subtype = rsub_t);
reset role;
grant usage on type rsub_t to regress_rsub;
set role regress_rsub;
create type rsub_r as range (subtype = rsub_t);
reset role;
drop type rsub_t cascade;
drop role regress_rsub;
