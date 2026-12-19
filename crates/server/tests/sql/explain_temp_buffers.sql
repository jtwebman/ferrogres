-- P5-80: EXPLAIN (ANALYZE, BUFFERS) against a stock server: the Buffers
-- line's temp read/written of a spilling sort and hash aggregate (serial
-- and under Gather Merge), the per-worker "Batches: .. Memory Usage: ..
-- Disk Usage: .." lines of a parallel hash aggregate, and the Planning
-- section's Buffers line. Shared block counts vary (hint bits, caches) and
-- are masked; temp counts are exact. ANALYZE reads every row (statistics
-- target 700 samples 210000), so both servers plan alike.

create function ef(query text, keepplan boolean default false, shape boolean default false) returns setof text language plpgsql as
$$
declare ln text; inplan bool := false;
begin
    for ln in execute query
    loop
        if ln = 'Planning:' then
            inplan := true;
            if not keepplan then continue; end if;
        elsif inplan and ln like '  %' then
            if not keepplan then continue; end if;
        else
            inplan := false;
        end if;
        ln := regexp_replace(ln, 'shared [^,]*', 'shared N');
        ln := regexp_replace(ln, '"Shared (Hit|Read|Dirtied|Written) Blocks": \d+', '"Shared \1 Blocks": N', 'g');
        ln := regexp_replace(ln, 'time=[0-9.]+\.\.[0-9.]+', 'time=N..N', 'g');
        if shape then
            -- which worker did how much varies: keep the line shapes only
            ln := regexp_replace(ln, '(temp read|written|Disk Usage|Disk|Batches|Memory Usage|Workers Planned|Workers Launched|Worker|rows|loops)[= :]+[0-9.]+', '\1=N', 'g');
        end if;
        return next ln;
    end loop;
end;
$$;

create table tb (i int4, g int4, s text) with (autovacuum_enabled = off);
insert into tb select i, i % 5000, md5(i::text) from generate_series(1, 200000) i;
set default_statistics_target = 700;
analyze tb;
reset default_statistics_target;

-- the first plan of tb in the session reads catalog buffers
select ef('explain (analyze, buffers, costs off, timing off, summary off) select count(*) from tb', true);

set work_mem = '64kB';
set hash_mem_multiplier = 1;
set max_parallel_workers_per_gather = 0;

select ef('explain (analyze, buffers, costs off, timing off, summary off) select g, count(*) from tb group by g');
select ef('explain (analyze, buffers, costs off, timing off, summary off) select * from tb order by s');
select ef('explain (analyze, buffers, costs off, timing off, summary off, format json) select g, count(*) from tb group by g');

set max_parallel_workers_per_gather = 2;
set parallel_leader_participation = off;
set parallel_setup_cost = 0;
set parallel_tuple_cost = 0;
set min_parallel_table_scan_size = 0;

select distinct l from ef('explain (analyze, buffers, costs off, timing off, summary off) select g, count(*) from tb group by g', false, true) l order by 1;
select distinct l from ef('explain (analyze, buffers, verbose, costs off, timing off, summary off) select g, count(*) from tb group by g', false, true) l order by 1;
