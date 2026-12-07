-- P1-347: join and partition_join leftovers. Index-made EC join clauses keep
-- the indexed table's member first (equivclass.c
-- generate_implied_equalities_for_column), partitionwise Merge Append keys
-- computed per child over PlaceHolderVars (createplan.c
-- prepare_sort_from_pathkeys), and nested loop parameters that read a lower
-- loop's parameter (ruleutils.c find_param_referent).
SET enable_partitionwise_join to true;
CREATE TABLE prt1 (a int, b int, c varchar) PARTITION BY RANGE(a);
CREATE TABLE prt1_p1 PARTITION OF prt1 FOR VALUES FROM (0) TO (250);
CREATE TABLE prt1_p3 PARTITION OF prt1 FOR VALUES FROM (500) TO (600);
CREATE TABLE prt1_p2 PARTITION OF prt1 FOR VALUES FROM (250) TO (500);
INSERT INTO prt1 SELECT i, i % 25, to_char(i, 'FM0000') FROM generate_series(0, 599) i WHERE i % 2 = 0;
CREATE INDEX iprt1_p1_a on prt1_p1(a);
CREATE INDEX iprt1_p2_a on prt1_p2(a);
CREATE INDEX iprt1_p3_a on prt1_p3(a);
ANALYZE prt1;
CREATE TABLE prt2 (a int, b int, c varchar) PARTITION BY RANGE(b);
CREATE TABLE prt2_p1 PARTITION OF prt2 FOR VALUES FROM (0) TO (250);
CREATE TABLE prt2_p2 PARTITION OF prt2 FOR VALUES FROM (250) TO (500);
CREATE TABLE prt2_p3 PARTITION OF prt2 FOR VALUES FROM (500) TO (600);
INSERT INTO prt2 SELECT i % 25, i, to_char(i, 'FM0000') FROM generate_series(0, 599) i WHERE i % 3 = 0;
CREATE INDEX iprt2_p1_b on prt2_p1(b);
CREATE INDEX iprt2_p2_b on prt2_p2(b);
CREATE INDEX iprt2_p3_b on prt2_p3(b);
ANALYZE prt2;
CREATE TABLE prt3 (a int, b int, c varchar) PARTITION BY RANGE(a);
CREATE TABLE prt3_p1 PARTITION OF prt3 FOR VALUES FROM (0) TO (250);
CREATE TABLE prt3_p2 PARTITION OF prt3 FOR VALUES FROM (250) TO (500);
CREATE TABLE prt3_p3 PARTITION OF prt3 FOR VALUES FROM (500) TO (600);
INSERT INTO prt3 SELECT lb + i / 2, i % 25, to_char(i, 'FM0000') FROM generate_series(0, 99) i, (VALUES (0), (250), (500)) v(lb);
CREATE INDEX iprt3_a ON prt3(a);
ANALYZE prt3;
CREATE TABLE prt4 (a int, b int, c varchar) PARTITION BY RANGE(a);
CREATE TABLE prt4_p1 PARTITION OF prt4 FOR VALUES FROM (0) TO (250);
CREATE TABLE prt4_p2 PARTITION OF prt4 FOR VALUES FROM (250) TO (500);
CREATE TABLE prt4_p3 PARTITION OF prt4 FOR VALUES FROM (500) TO (600);
INSERT INTO prt4 SELECT lb + i / 5, i % 25, to_char(i % 5, 'FM0000') FROM generate_series(0, 249) i, (VALUES (0), (250), (500)) v(lb);
CREATE INDEX iprt4_c_a ON prt4(c, a);
ANALYZE prt4;
create table j_tk (unique1 int, unique2 int, hundred int, ten int);
insert into j_tk select g, (g * 7919) % 10000, g % 100, g % 10 from generate_series(0, 9999) g;
create index j_tk_u1 on j_tk (unique1);
create index j_tk_u2 on j_tk (unique2);
create table j_i4 (f1 int);
insert into j_i4 values (0), (123456), (-123456), (2147), (-2147);
create table j_i8 (q1 int8, q2 int8);
insert into j_i8 values (123, 456), (123, 4567890123456789), (4567890123456789, 123);
create table j_text (f1 text);
insert into j_text values ('doh!'), ('hi de ho neighbor');
analyze j_tk;
analyze j_i4;
analyze j_i8;
analyze j_text;

-- the parameterized child joins' clauses
SET enable_hashjoin TO false;
SET enable_mergejoin TO false;
EXPLAIN (COSTS OFF)
SELECT t1.a, t1.c, t2.a, t2.c FROM prt4 t1 LEFT JOIN
  (SELECT t3.a, COALESCE(t3.c, t4.c) AS c FROM prt3 t3 JOIN prt1 t4 ON t3.a = t4.a
   WHERE t4.b = 0) t2 ON t1.a = t2.a
  WHERE t1.c = t2.c AND t2.a IS NOT NULL ORDER BY t1.a, t1.c;
SELECT t1.a, t1.c, t2.a, t2.c FROM prt4 t1 LEFT JOIN
  (SELECT t3.a, COALESCE(t3.c, t4.c) AS c FROM prt3 t3 JOIN prt1 t4 ON t3.a = t4.a
   WHERE t4.b = 0) t2 ON t1.a = t2.a
  WHERE t1.c = t2.c AND t2.a IS NOT NULL ORDER BY t1.a, t1.c;
RESET enable_hashjoin;
RESET enable_mergejoin;

-- sorting a child join by an expression containing a PlaceHolderVar
SET enable_seqscan TO false;
EXPLAIN (COSTS OFF)
SELECT s.x + 0 FROM prt1 t0 LEFT JOIN
  (SELECT t1.a, COALESCE(t2.a, t1.b) AS x FROM prt1 t1 JOIN prt2 t2 ON t1.a = t2.b) s
  ON true WHERE s.a = s.x + 0 AND t0.a = 0 ORDER BY 1;
SELECT s.x + 0 FROM prt1 t0 LEFT JOIN
  (SELECT t1.a, COALESCE(t2.a, t1.b) AS x FROM prt1 t1 JOIN prt2 t2 ON t1.a = t2.b) s
  ON true WHERE s.a = s.x + 0 AND t0.a = 0 ORDER BY 1;
RESET enable_seqscan;

-- an index-made clause: the indexed table's member first
begin;
set local from_collapse_limit to 1;
explain (costs off)
select count(*) from j_i4 t1,
  lateral (select * from j_tk t2,
           lateral (select t2.ten as x offset 0) s0
           join j_tk t3 on t3.unique2 = t1.f1
           where t3.unique1 = t2.hundred + s0.x) ss1;
select count(*) from j_i4 t1,
  lateral (select * from j_tk t2,
           lateral (select t2.ten as x offset 0) s0
           join j_tk t3 on t3.unique2 = t1.f1
           where t3.unique1 = t2.hundred + s0.x) ss1;
rollback;

-- a loop parameter whose referent is a lower loop's parameter
explain (verbose, costs off)
select * from
  j_text t1
  left join j_i8 i8
  on i8.q2 = 123,
  lateral (select i8.q1, t2.f1 from j_text t2 limit 1) as ss1,
  lateral (select ss1.* from j_text t3 limit 1) as ss2
where t1.f1 = ss2.f1;
select * from
  j_text t1
  left join j_i8 i8
  on i8.q2 = 123,
  lateral (select i8.q1, t2.f1 from j_text t2 limit 1) as ss1,
  lateral (select ss1.* from j_text t3 limit 1) as ss2
where t1.f1 = ss2.f1;
