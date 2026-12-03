-- P1-128 opclass_index_files: btree indexes on record, range, enum, array
-- columns (built on one server, checked and scanned by the other).
create type rt as (a int, b text);
create type col as enum ('red', 'green', 'blue');
alter type col add value 'amber' before 'red';
alter type col add value 'pink' after 'green';
create table oc (id int, r rt, g int4range, c col, ia int[], ra rt[], ca col[]);
insert into oc
  select i, case when i % 97 = 0 then null else row(i % 50, md5((i % 301)::text))::rt end,
    int4range(i % 100, i % 100 + (i % 7) + 1),
    (array['amber', 'red', 'green', 'pink', 'blue'])[i % 5 + 1]::col,
    array[i % 13, i % 5], array[row(i % 9, 'x')::rt],
    array[(array['amber', 'red', 'green', 'pink', 'blue'])[i % 5 + 1]::col]
  from generate_series(1, 4000) i;
create index oc_r on oc (r);
create index oc_ri on oc (r record_image_ops);
create index oc_g on oc (g);
create index oc_c on oc (c);
create index oc_ia on oc (ia);
create index oc_ra on oc (ra);
create index oc_ca on oc (ca desc nulls first);
create unique index oc_u on oc (c, g, id);
analyze oc;
