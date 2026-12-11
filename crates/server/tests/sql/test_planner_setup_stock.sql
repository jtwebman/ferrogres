-- P8-15: stock's side: regress.so's test_support_func, eqsel.
CREATE FUNCTION test_support_func(internal) RETURNS internal
    AS '@REGRESSLIB@', 'test_support_func' LANGUAGE C STRICT;
CREATE OPERATOR === (PROCEDURE = int4eq, LEFTARG = int4, RIGHTARG = int4,
    RESTRICT = eqsel);
CREATE OPERATOR CLASS test_int4_minmax FOR TYPE int4 USING brin AS
    OPERATOR 1 <, OPERATOR 2 <=, OPERATOR 3 =, OPERATOR 4 >=, OPERATOR 5 >,
    FUNCTION 1 brin_minmax_opcinfo(internal),
    FUNCTION 2 brin_minmax_add_value(internal, internal, internal, internal),
    FUNCTION 3 brin_minmax_consistent(internal, internal, internal),
    FUNCTION 4 brin_minmax_union(internal, internal, internal);
