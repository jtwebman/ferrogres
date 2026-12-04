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
