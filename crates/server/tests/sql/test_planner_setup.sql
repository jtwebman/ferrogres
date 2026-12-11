-- P8-15: our side: the test_planner extension library (crates/contrib/src/test_planner.rs).
CREATE FUNCTION test_support_func(internal) RETURNS internal
    AS '$libdir/test_planner', 'test_support_func' LANGUAGE C STRICT;
-- named eqsel, in another schema: the symbol decides, not the name
CREATE SCHEMA est;
CREATE FUNCTION est.eqsel(internal, oid, internal, integer) RETURNS float8
    AS '$libdir/test_planner', 'test_eqsel' LANGUAGE C STRICT;
CREATE OPERATOR === (PROCEDURE = int4eq, LEFTARG = int4, RIGHTARG = int4,
    RESTRICT = est.eqsel);
