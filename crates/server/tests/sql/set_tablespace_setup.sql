SET allow_in_place_tablespaces = true;
CREATE TABLESPACE stc_a LOCATION '';
CREATE TABLESPACE stc_b LOCATION '';
CREATE TABLE stc_t (a int PRIMARY KEY, b text) TABLESPACE stc_a;
INSERT INTO stc_t SELECT g, (SELECT string_agg(md5(g::text || i::text), '') FROM generate_series(1, 300) i) FROM generate_series(1, 200) g;
CREATE INDEX stc_t_b ON stc_t (left(b, 40)) TABLESPACE stc_a;
VACUUM stc_t;
CHECKPOINT;
