-- P1-128 opclass_index_files: btree indexes on range, enum, array and
-- composite columns (built on one server, checked and scanned by the other).
create type col as enum ('red', 'green', 'blue');
alter type col add value 'amber' before 'red';
alter type col add value 'pink' after 'green';
create type rc as (c col, g int4range, n int);
create table oc (id int, g int4range, c col, ia int[], ca col[], ma int4multirange, r rc);
insert into oc
  select i,
    int4range(i % 100, i % 100 + (i % 7) + 1),
    (array['amber', 'red', 'green', 'pink', 'blue'])[i % 5 + 1]::col,
    array[i % 13, i % 5],
    array[(array['amber', 'red', 'green', 'pink', 'blue'])[i % 5 + 1]::col],
    int4multirange(int4range(i % 100, i % 100 + 2), int4range(i % 100 + 10, i % 100 + 12)),
    row((array['amber', 'red', 'green', 'pink', 'blue'])[i % 5 + 1]::col,
        int4range(i % 10, i % 10 + 3), i % 11)::rc
  from generate_series(1, 4000) i;
create index oc_g on oc (g);
create index oc_c on oc (c);
create index oc_ia on oc (ia);
create index oc_ca on oc (ca desc nulls first);
create index oc_ma on oc (ma);
create index oc_r on oc (r);
create unique index oc_u on oc (c, g, id);
analyze oc;
