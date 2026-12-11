-- P8-16: a library loads on first use of one of its functions / a DO block
-- of its language; each \c starts a session that has not loaded plpgsql.
CREATE FUNCTION lfu_f() RETURNS int LANGUAGE plpgsql AS $$ BEGIN RETURN 1; END $$;
\c -
SHOW plpgsql.variable_conflict;
SELECT lfu_f();
SHOW plpgsql.variable_conflict;
SHOW plpgsql.print_strict_params;
SET plpgsql.extra_warnings TO shadowed_variables, too_many_rows;
SHOW plpgsql.extra_warnings;
SET plpgsql.extra_errors TO 'Too_Many_Rows';
SHOW plpgsql.extra_errors;
SET plpgsql.extra_errors TO "strict_multi_assignment", "x";
SET plpgsql.extra_errors TO all, too_many_rows;
SET plpgsql.extra_warnings TO none;
SHOW plpgsql.extra_warnings;
\c -
-- placeholder set before first use, then first use
SET plpgsql.print_strict_params TO on;
SET plpgsql.extra_warnings TO 'shadowed_variables, too_many_rows';
SHOW plpgsql.print_strict_params;
SELECT lfu_f();
SHOW plpgsql.print_strict_params;
SHOW plpgsql.extra_warnings;
\c -
-- invalid placeholder values: WARNING at load, boot value kept
SET plpgsql.extra_errors TO 'bogus';
SET plpgsql.variable_conflict TO 'nonsense';
SET plpgsql.check_asserts TO 'maybe';
DO $$ BEGIN END $$;
SHOW plpgsql.extra_errors;
SHOW plpgsql.variable_conflict;
SHOW plpgsql.check_asserts;
\c -
SET plpgsql.variable_conflict TO use_column;
SELECT lfu_f();
SHOW plpgsql.variable_conflict;
DROP FUNCTION lfu_f();
