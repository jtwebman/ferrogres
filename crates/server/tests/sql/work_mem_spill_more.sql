-- P2-57: more of the executor bounded by work_mem: scroll and WITH HOLD
-- cursors' stores, function scans, window partitions read lazily and
-- trimmed, sorts inside aggregates, incremental sorts; the same rows at
-- 64kB as in memory, EXPLAIN ANALYZE's lines, no temporary files left.
create function explain_filter(text) returns setof text language plpgsql as $$
declare
  ln text;
begin
  for ln in execute $1 loop
    ln := regexp_replace(ln, '\m\d+kB', 'NkB', 'g');
    return next ln;
  end loop;
end;
$$;
create table big as
  select g as id, g % 1000 as k, md5(g::text) as t from generate_series(1, 40000) g;
analyze big;
set max_parallel_workers_per_gather = 0;
set work_mem = '64kB';

-- a scroll cursor over a big result, backward and forward
begin;
declare c scroll cursor for select id, t from big where id % 3 <> 0;
fetch 2 from c;
move forward 20000 in c;
fetch backward 2 from c;
fetch absolute 3 from c;
fetch last from c;
fetch relative -15000 from c;
move backward all in c;
fetch next from c;
fetch absolute -1 from c;
commit;
-- WITH HOLD cursors survive commit: NO SCROLL and SCROLL
begin;
declare h no scroll cursor with hold for select id, t from big order by t;
declare hs scroll cursor with hold for select id, k from big where k < 500 order by id desc;
fetch 3 from h;
fetch 2 from hs;
commit;
fetch 2 from h;
move forward 30000 in h;
fetch all from h;
fetch backward 2 from h;
fetch last from hs;
fetch absolute 10000 from hs;
fetch backward 3 from hs;
fetch first from hs;
close h;
close hs;
select count(*) from pg_ls_tmpdir();
