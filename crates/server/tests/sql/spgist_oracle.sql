-- P4-4 spgist_files: SP-GiST indexes built and grown without repeated
-- keys (stock picks allTheSame nodes at random): picksplits, moved leaf
-- chains, added nodes, prefix splits, long values, NULLs, a VACUUM of an
-- aborted insert. Heap rows never get shorter
-- (stock's free space map would put them in earlier pages).
create table sq (id int4, p point, t text, b box) with (autovacuum_enabled = off);
insert into sq select i, point(i % 97, (i * 31) % 89), 'w' || i || repeat('x', i % 5),
    box(point(i % 97, (i * 31) % 89), point(i % 97 + 1 + i % 3, (i * 31) % 89 + 2))
  from generate_series(1, 2000) i
  union all select 0, null, null, null
  union all select 5002, '(1000, 1000)', '', null;
create index sq_quad on sq using spgist (p);
create index sq_kd on sq using spgist (p kd_point_ops);
create index sq_t on sq using spgist (t);
create index sq_b on sq using spgist (b);
insert into sq select i, point(i % 97 + 0.5, (i * 31) % 89 + 0.25), 'v' || i || repeat('y', (i - 2001) / 10),
    box(point(i % 97 + 0.5, (i * 31) % 89), point(i % 97 + 3, (i * 31) % 89 + 0.5 + i % 4))
  from generate_series(2001, 5000) i;
insert into sq values (5001, null, 'n' || repeat('n', 400), null);
begin;
insert into sq select i, point(i % 97 + 0.75, (i * 31) % 89 + 0.75), 'r' || i || repeat('z', 400),
    box(point(i % 97 + 0.75, (i * 31) % 89), point(i % 97 + 1, (i * 31) % 89 + 0.25))
  from generate_series(5003, 6000) i;
rollback;
vacuum sq;
