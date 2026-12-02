-- P1-112: psql's publication and subscription displays
CREATE TABLE pp_t1 (a int PRIMARY KEY, b int, c int);
CREATE TABLE pp_t2 (x int, y text);
CREATE SCHEMA pp_s1;
CREATE TABLE pp_s1.t3 (x int);
CREATE TABLE pp_parted (k int, v text) PARTITION BY RANGE (k);
CREATE TABLE pp_parted1 PARTITION OF pp_parted FOR VALUES FROM (0) TO (10);
CREATE SEQUENCE pp_seq;
CREATE PUBLICATION pp_p1 FOR TABLE pp_t1 (a, b) WHERE (a > 0), pp_t2;
CREATE PUBLICATION pp_p2 FOR TABLES IN SCHEMA pp_s1;
CREATE PUBLICATION pp_p3 FOR ALL TABLES EXCEPT (TABLE pp_t2) WITH (publish = 'insert, update');
CREATE PUBLICATION pp_p4 FOR TABLE pp_parted WITH (publish_via_partition_root = true);
COMMENT ON PUBLICATION pp_p4 IS 'with comment';
\dRp
\dRp+
\dRp+ pp_p1
\dRp pp_p2
\d+ pp_t1
\d+ pp_t2
\d+ pp_s1.t3
\d+ pp_parted
\d+ pp_parted1
\dn+ pp_s1
\d+ pp_seq
CREATE SUBSCRIPTION pp_sub CONNECTION 'host=localhost dbname=x' PUBLICATION pp_p1, pp_p2 WITH (connect = false);
ALTER SUBSCRIPTION pp_sub SET (slot_name = NONE);
COMMENT ON SUBSCRIPTION pp_sub IS 'sub comment';
\dRs
\dRs+
DROP SUBSCRIPTION pp_sub;
DROP PUBLICATION pp_p1, pp_p2, pp_p3, pp_p4;
