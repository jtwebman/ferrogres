-- P1-250: hash of arrays uses the element collation's hash (nondeterministic ICU).
CREATE COLLATION case_sensitive (provider = icu, locale = '');
CREATE COLLATION case_insensitive (provider = icu, locale = '@colStrength=secondary', deterministic = false);
SELECT hash_array(ARRAY['def'] COLLATE case_insensitive) = hash_array(ARRAY['DEF'] COLLATE case_insensitive);
SELECT hash_array(ARRAY['def'] COLLATE case_sensitive) = hash_array(ARRAY['DEF'] COLLATE case_sensitive);
SELECT hash_array_extended(ARRAY['def'] COLLATE case_insensitive, 7) = hash_array_extended(ARRAY['DEF'] COLLATE case_insensitive, 7);
CREATE TABLE test22a (a int, b text[] COLLATE case_sensitive) PARTITION BY HASH (b);
CREATE TABLE test22a_0 PARTITION OF test22a FOR VALUES WITH (MODULUS 2, REMAINDER 0);
CREATE TABLE test22a_1 PARTITION OF test22a FOR VALUES WITH (MODULUS 2, REMAINDER 1);
INSERT INTO test22a VALUES (1, ARRAY['def']);
INSERT INTO test22a VALUES (2, ARRAY['DEF']);
SELECT (SELECT count(*) FROM test22a_0) = (SELECT count(*) FROM test22a_1);
CREATE TABLE test23a (a int, b text[] COLLATE case_insensitive) PARTITION BY HASH (b);
CREATE TABLE test23a_0 PARTITION OF test23a FOR VALUES WITH (MODULUS 2, REMAINDER 0);
CREATE TABLE test23a_1 PARTITION OF test23a FOR VALUES WITH (MODULUS 2, REMAINDER 1);
INSERT INTO test23a VALUES (1, ARRAY['def']);
INSERT INTO test23a VALUES (2, ARRAY['DEF']);
SELECT (SELECT count(*) FROM test23a_0) <> (SELECT count(*) FROM test23a_1);
CREATE TABLE test23b (a int, b varchar[] COLLATE case_insensitive) PARTITION BY HASH (b);
CREATE TABLE test23b_0 PARTITION OF test23b FOR VALUES WITH (MODULUS 3, REMAINDER 0);
CREATE TABLE test23b_1 PARTITION OF test23b FOR VALUES WITH (MODULUS 3, REMAINDER 1);
CREATE TABLE test23b_2 PARTITION OF test23b FOR VALUES WITH (MODULUS 3, REMAINDER 2);
INSERT INTO test23b VALUES (1, ARRAY['abc','x']), (2, ARRAY['ABC','X']), (3, ARRAY['q']), (4, ARRAY['Q']), (5, NULL);
-- equal-under-collation arrays share a partition (which one is platform-dependent)
SELECT count(DISTINCT tableoid) <= 3 AND count(DISTINCT tableoid) FILTER (WHERE a IN (1, 2)) = 1
   AND count(DISTINCT tableoid) FILTER (WHERE a IN (3, 4)) = 1 FROM test23b;
