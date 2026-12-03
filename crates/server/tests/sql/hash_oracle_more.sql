-- P4-3 hash_index_files: more inserts into the other server's indexes
-- (overflow pages, splits).
insert into hx select i, 7 from generate_series(40001, 41000) i;
insert into hx select i, i * 3 from generate_series(41001, 52000) i;
insert into hy select md5(i::text) from generate_series(40001, 45000) i;
