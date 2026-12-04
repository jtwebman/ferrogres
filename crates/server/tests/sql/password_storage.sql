-- P1-204: password storage. Salts are random, so mask them.
SET password_encryption = 'scram-sha-256';
SET scram_iterations = 5000;
CREATE ROLE ps_a PASSWORD 'secret1';
SET password_encryption = 'md5';
CREATE ROLE ps_b PASSWORD 'secret2';
ALTER ROLE ps_a PASSWORD 'secret3';
SET md5_password_warnings = off;
ALTER ROLE ps_b PASSWORD 'secret4';
RESET md5_password_warnings;
SELECT rolname, regexp_replace(rolpassword, '\$([a-zA-Z0-9+/=]+)\$([a-zA-Z0-9+=/]+):([a-zA-Z0-9+/=]+)', '$<salt>$<storedkey>:<serverkey>') AS p
  FROM pg_authid WHERE rolname LIKE 'ps\_%' ORDER BY 1;
SELECT rolname, length(rolpassword), rolpassword !~ 'secret' AS hashed FROM pg_authid WHERE rolname LIKE 'ps\_%' ORDER BY 1;
-- already hashed input stays as is
ALTER ROLE ps_a PASSWORD 'md5cd3578025fe2c3d7ed1b9a9b26238b70';
ALTER ROLE ps_b PASSWORD 'SCRAM-SHA-256$4096:VLK4RMaQLCvNtQ==$6YtlR4t69SguDiwFvbVgVZtuz6gpJQQqUMZ7IQJK5yI=:ps75jrHeYU4lXCcXI4O8oIdJ3eO8o2jirjruw9phBTo=';
SELECT rolname, rolpassword FROM pg_authid WHERE rolname LIKE 'ps\_%' ORDER BY 1;
-- md5 of the user name is cleared on rename
ALTER ROLE ps_a RENAME TO ps_c;
ALTER ROLE ps_b RENAME TO ps_d;
SELECT rolname, rolpassword IS NULL AS cleared FROM pg_authid WHERE rolname LIKE 'ps\_%' ORDER BY 1;
-- empty passwords in any form
ALTER ROLE ps_c PASSWORD '';
ALTER ROLE ps_c PASSWORD 'md5ff3c4e4a4b4cdb9a9e8ba2dd12e6f2de0';
SELECT rolpassword IS NULL AS cleared FROM pg_authid WHERE rolname = 'ps_c';
SET password_encryption = 'scram-sha-256';
ALTER ROLE ps_c PASSWORD 'SCRAM-SHA-256$1234';
SELECT regexp_replace(rolpassword, '\$.*', '') FROM pg_authid WHERE rolname = 'ps_c';
DROP ROLE ps_c;
DROP ROLE ps_d;
