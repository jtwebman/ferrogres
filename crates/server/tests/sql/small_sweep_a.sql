-- P1-221: small regress-file fixes (copy2, psql_pipeline, ...). Both protocols.
-- COPY ON_ERROR ignore with a C input function (no soft errors): must fail
CREATE TYPE widget;
CREATE FUNCTION widget_in(cstring) RETURNS widget AS '@REGRESSLIB@' LANGUAGE C STRICT IMMUTABLE;
CREATE FUNCTION widget_out(widget) RETURNS cstring AS '@REGRESSLIB@' LANGUAGE C STRICT IMMUTABLE;
CREATE TYPE widget (internallength = 24, input = widget_in, output = widget_out, alignment = double);
CREATE TABLE hard_err(foo widget);
COPY hard_err FROM STDIN WITH (on_error ignore);
1
\.
-- cross-partition UPDATE: RLS WITH CHECK runs after the destination's BEFORE ROW trigger
CREATE TABLE rp (a text, c int) PARTITION BY RANGE (a);
CREATE TABLE rp_a PARTITION OF rp FOR VALUES FROM ('a') TO ('b');
CREATE TABLE rp_b PARTITION OF rp FOR VALUES FROM ('b') TO ('c');
ALTER TABLE rp ENABLE ROW LEVEL SECURITY;
CREATE USER regress_sweep_user;
GRANT ALL ON rp TO regress_sweep_user;
CREATE POLICY seeall ON rp AS PERMISSIVE FOR SELECT USING (true);
CREATE POLICY pol ON rp FOR UPDATE USING (true) WITH CHECK (c % 2 = 0);
INSERT INTO rp VALUES ('a', 200);
SET SESSION AUTHORIZATION regress_sweep_user;
UPDATE rp SET a = 'b', c = 151 WHERE a = 'a';
RESET SESSION AUTHORIZATION;
CREATE FUNCTION rp_b_trig() RETURNS trigger AS $$ BEGIN NEW.c = NEW.c + 1; RETURN NEW; END $$ LANGUAGE plpgsql;
CREATE TRIGGER rp_b_t BEFORE INSERT ON rp_b FOR EACH ROW EXECUTE PROCEDURE rp_b_trig();
SET SESSION AUTHORIZATION regress_sweep_user;
UPDATE rp SET a = 'b', c = 151 WHERE a = 'a';
SELECT tableoid::regclass, * FROM rp;
UPDATE rp SET a = 'a', c = 150 WHERE a = 'b';
RESET SESSION AUTHORIZATION;
SELECT tableoid::regclass, * FROM rp;
-- TRUNCATE checks privileges only on the named table, not its inheritance children
CREATE USER regress_sweep_u2;
CREATE TABLE tp1 (f1 int);
CREATE TABLE tc1 (fz int) INHERITS (tp1);
GRANT TRUNCATE ON tp1 TO regress_sweep_u2;
SET SESSION AUTHORIZATION regress_sweep_u2;
TRUNCATE tp1;
TRUNCATE tc1;
RESET SESSION AUTHORIZATION;
