SELECT gist_translate_cmptype_common(7);
SELECT gist_translate_cmptype_common(3);
CREATE FUNCTION e_rows(q text) RETURNS text LANGUAGE plpgsql AS $$ DECLARE r text; BEGIN FOR r IN EXECUTE 'explain ' || q LOOP RETURN regexp_replace(r, 'cost=[0-9.]+\.\.[0-9.]+', 'cost=N..N'); END LOOP; END $$;
SELECT e_rows('SELECT * FROM generate_series(1.0, 25.0) g(s)');
SELECT e_rows('SELECT * FROM generate_series(1.0, 25.0, 2.0) g(s)');
SELECT e_rows('SELECT * FROM generate_series(25.0, 1.0, -1.0) g(s)');
SELECT e_rows('SELECT * FROM generate_series(25.0, 1.0, 1.0) g(s)');
SELECT e_rows('SELECT * FROM generate_series(25.0, NULL, 1.0) g(s)');
SELECT e_rows('SELECT * FROM generate_series(1.0, ''NaN''::numeric) g(s)');
