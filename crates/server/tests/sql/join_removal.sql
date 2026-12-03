-- P1-176: join removal and semijoin reduction (analyzejoins.c).
-- A left join to a relation distinct for the join quals whose columns
-- nothing above reads is dropped; a semi join to such a relation becomes
-- an inner join.
CREATE TABLE jr_a (id int PRIMARY KEY, b_id int);
CREATE TABLE jr_b (id int PRIMARY KEY, c_id int);
CREATE TABLE jr_c (id int PRIMARY KEY);
CREATE TABLE jr_d (a int, b int);
CREATE TABLE jr_e (id1 int, id2 int, PRIMARY KEY (id1, id2));
CREATE TABLE jr_p (id int PRIMARY KEY) PARTITION BY RANGE (id);
CREATE TABLE jr_p1 PARTITION OF jr_p FOR VALUES FROM (0) TO (10);
INSERT INTO jr_a VALUES (0, 0), (1, NULL);
INSERT INTO jr_b VALUES (0, 0), (1, NULL);
INSERT INTO jr_c VALUES (0), (1);
INSERT INTO jr_d VALUES (1, 3), (2, 2), (3, 1);
INSERT INTO jr_e VALUES (0, 0), (2, 2), (3, 1);

-- removable
EXPLAIN (COSTS OFF) SELECT jr_a.* FROM jr_a LEFT JOIN jr_b ON jr_a.b_id = jr_b.id;
SELECT jr_a.* FROM jr_a LEFT JOIN jr_b ON jr_a.b_id = jr_b.id ORDER BY 1;
EXPLAIN (COSTS OFF)
  SELECT jr_a.* FROM jr_a LEFT JOIN (jr_b LEFT JOIN jr_c ON jr_b.c_id = jr_c.id)
  ON jr_a.b_id = jr_b.id;
EXPLAIN (COSTS OFF)
  SELECT jr_a.* FROM jr_a LEFT JOIN jr_b ON jr_a.id = jr_b.id
  LEFT JOIN jr_e ON jr_e.id1 = jr_a.b_id AND jr_b.c_id = jr_e.id2;
EXPLAIN (COSTS OFF)
  SELECT jr_a.* FROM jr_a LEFT JOIN jr_e ON jr_e.id1 = jr_a.b_id AND jr_e.id2 = 1;
EXPLAIN (COSTS OFF)
  SELECT jr_d.* FROM jr_d LEFT JOIN (SELECT DISTINCT * FROM jr_b) s ON jr_d.a = s.id AND jr_d.b = s.c_id;
EXPLAIN (COSTS OFF)
  SELECT jr_d.* FROM jr_d LEFT JOIN (SELECT b.id FROM jr_b b GROUP BY b.id) s ON jr_d.a = s.id;
EXPLAIN (COSTS OFF)
  SELECT jr_d.* FROM jr_d LEFT JOIN (SELECT id FROM jr_b UNION SELECT id FROM jr_c) s ON jr_d.a = s.id;
EXPLAIN (COSTS OFF) SELECT jr_a.* FROM jr_a LEFT JOIN jr_p pb ON jr_a.b_id = pb.id;
EXPLAIN (COSTS OFF)
  SELECT jr_d.a FROM jr_d LEFT JOIN jr_a ON jr_d.a = jr_a.id LEFT JOIN jr_b ON jr_a.b_id = jr_b.id;
-- not removable: a column read above, a non-unique or partial match,
-- a non-equality, a column from WHERE
EXPLAIN (COSTS OFF) SELECT jr_a.*, jr_b.c_id FROM jr_a LEFT JOIN jr_b ON jr_a.b_id = jr_b.id;
EXPLAIN (COSTS OFF) SELECT jr_a.* FROM jr_a LEFT JOIN jr_d ON jr_a.id = jr_d.a;
EXPLAIN (COSTS OFF) SELECT jr_a.* FROM jr_a LEFT JOIN jr_e ON jr_a.id = jr_e.id1;
EXPLAIN (COSTS OFF) SELECT jr_a.* FROM jr_a LEFT JOIN jr_b ON jr_a.b_id > jr_b.id;
EXPLAIN (COSTS OFF)
  SELECT jr_a.* FROM jr_a LEFT JOIN jr_b ON jr_a.b_id = jr_b.id WHERE jr_b.c_id IS NULL;
EXPLAIN (COSTS OFF)
  SELECT jr_a.* FROM jr_a LEFT JOIN jr_b ON jr_a.b_id = jr_b.id ORDER BY jr_b.c_id;
EXPLAIN (COSTS OFF)
  SELECT jr_a.* FROM jr_a LEFT JOIN jr_b ON jr_a.b_id = jr_b.id
  LEFT JOIN jr_c ON jr_c.id = jr_b.c_id;
SELECT jr_a.* FROM jr_a LEFT JOIN jr_d ON jr_a.id = jr_d.a ORDER BY 1;

-- semi joins to a unique relation are inner joins
EXPLAIN (COSTS OFF) SELECT * FROM jr_d WHERE a IN (SELECT id FROM jr_b);
SELECT * FROM jr_d WHERE a IN (SELECT id FROM jr_b) ORDER BY 1;
EXPLAIN (COSTS OFF) SELECT * FROM jr_d WHERE EXISTS (SELECT 1 FROM jr_e WHERE id1 = a AND id2 = b);
EXPLAIN (COSTS OFF) SELECT * FROM jr_d WHERE EXISTS (SELECT 1 FROM jr_e WHERE id1 = a);
EXPLAIN (COSTS OFF)
  SELECT id FROM jr_a WHERE id IN (SELECT jr_b.id FROM jr_b LEFT JOIN jr_c ON jr_b.id = jr_c.id);
