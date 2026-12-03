-- P4-5 brin_index_files: more rows into sql/brin_oracle.sql's indexes.
insert into bo select i, 'y' || i, box(point(i, 0), point(i + 1, 1)), inet '10.9.0.0' + i,
    int4range(i, i + 1), repeat('p', 400)
  from generate_series(3501, 3700) i;
insert into bo values (-1000, 'a', null, null, null, repeat('a', 400));
select brin_summarize_new_values('bo_id') >= 0;
select brin_summarize_new_values('bo_incl') >= 0;
select brin_summarize_new_values('bo_bloom') >= 0, brin_summarize_new_values('bo_multi') >= 0;
insert into bw select i, repeat('z', 900) from generate_series(13001, 13500) i;
insert into bw values (-7, repeat('z', 900));
vacuum bo, bw;
