-- P4-4 spgist_files: more rows into the other server's sq indexes.
insert into sq select i, point(i % 97 + 0.125, (i * 31) % 89 + 0.5), 'm' || i || repeat('q', 450),
    box(point(i % 97 + 0.125, (i * 31) % 89), point(i % 97 + 2, (i * 31) % 89 + 1))
  from generate_series(7001, 8500) i;
