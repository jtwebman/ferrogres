-- P1-130 composite_files: composite datums stored by one server and read
-- by the other (stock's layout: HEAP_IS_DATUM, attribute version in the
-- header, inner values flattened).
create type pt as (x int, y text);
create domain dpt as pt check ((value).x >= 0);
create type nest as (p pt, tag text, ps pt[]);
create table cf (id int, p pt, d dpt, pa pt[], n nest, big pt);
insert into cf
  select i,
    case when i % 7 = 0 then null else row(i % 50, 't' || (i % 9))::pt end,
    row(i, case when i % 3 = 0 then null else 'd' || i end)::dpt,
    array[row(i, 'a')::pt, null, row(null, 'b' || i)::pt],
    row(row(i % 5, null)::pt, 'tag' || i, array[row(i, 'n')::pt])::nest,
    case when i % 100 = 1 then row(i, repeat('long' || i, 5000))::pt end
  from generate_series(1, 2000) i;
insert into cf values (0, row(null, null), row(0, null), '{}', row(null, null, null), null);
-- a non-compressible long value inside a composite (stored out of line)
insert into cf (id, big)
  select 5000, row(1, string_agg(md5(i::text), ''))::pt from generate_series(1, 400) i;
create index cf_p on cf (p);
create index cf_n on cf (n);
analyze cf;
