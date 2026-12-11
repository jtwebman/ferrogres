-- P8-15: our side: the test_planner extension library (crates/contrib/src/test_planner.rs).
CREATE FUNCTION test_support_func(internal) RETURNS internal
    AS '$libdir/test_planner', 'test_support_func' LANGUAGE C STRICT;
-- named eqsel, in another schema: the symbol decides, not the name
CREATE SCHEMA est;
CREATE FUNCTION est.eqsel(internal, oid, internal, integer) RETURNS float8
    AS '$libdir/test_planner', 'test_eqsel' LANGUAGE C STRICT;
CREATE OPERATOR === (PROCEDURE = int4eq, LEFTARG = int4, RIGHTARG = int4,
    RESTRICT = est.eqsel);
-- a BRIN opclass of the extension's (brin_minmax.c in Rust)
CREATE FUNCTION test_brin_minmax_opcinfo(internal) RETURNS internal
    AS '$libdir/test_planner' LANGUAGE C STRICT;
CREATE FUNCTION test_brin_minmax_add_value(internal, internal, internal, internal)
    RETURNS bool AS '$libdir/test_planner' LANGUAGE C STRICT;
CREATE FUNCTION test_brin_minmax_consistent(internal, internal, internal)
    RETURNS bool AS '$libdir/test_planner' LANGUAGE C STRICT;
CREATE FUNCTION test_brin_minmax_union(internal, internal, internal)
    RETURNS bool AS '$libdir/test_planner' LANGUAGE C STRICT;
CREATE OPERATOR CLASS test_int4_minmax FOR TYPE int4 USING brin AS
    OPERATOR 1 <, OPERATOR 2 <=, OPERATOR 3 =, OPERATOR 4 >=, OPERATOR 5 >,
    FUNCTION 1 test_brin_minmax_opcinfo(internal),
    FUNCTION 2 test_brin_minmax_add_value(internal, internal, internal, internal),
    FUNCTION 3 test_brin_minmax_consistent(internal, internal, internal),
    FUNCTION 4 test_brin_minmax_union(internal, internal, internal);
