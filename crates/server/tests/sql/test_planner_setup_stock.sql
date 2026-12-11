-- P8-15: stock's side: regress.so's test_support_func, eqsel.
CREATE FUNCTION test_support_func(internal) RETURNS internal
    AS '@REGRESSLIB@', 'test_support_func' LANGUAGE C STRICT;
CREATE OPERATOR === (PROCEDURE = int4eq, LEFTARG = int4, RIGHTARG = int4,
    RESTRICT = eqsel);
