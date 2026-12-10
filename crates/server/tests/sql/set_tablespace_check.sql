SELECT count(*), sum(length(b)), min(a), max(a) FROM stc_t;
SELECT count(*) FROM stc_t WHERE a = 150;
SELECT count(*) FROM stc_t WHERE left(b, 40) = (SELECT left(b, 40) FROM stc_t WHERE a = 7);
SELECT c.relname, t.spcname FROM pg_class c JOIN pg_tablespace t ON t.oid = c.reltablespace WHERE t.spcname LIKE 'stc_%' AND c.relname NOT LIKE 'pg_toast%' ORDER BY 1;
SELECT count(*) AS toast_in_spc FROM pg_class c JOIN pg_tablespace t ON t.oid = c.reltablespace WHERE t.spcname LIKE 'stc_%' AND c.relname LIKE 'pg_toast%';
WITH db AS (SELECT oid FROM pg_database WHERE datname = current_database()),
 dirs AS (
   SELECT 'base/' || db.oid AS d FROM db
   UNION ALL
   SELECT 'pg_tblspc/' || t.oid || '/' || v || '/' || db.oid
     FROM db, pg_tablespace t, LATERAL pg_ls_dir('pg_tblspc/' || t.oid) v
     WHERE t.spcname LIKE 'stc_%'),
 files AS (SELECT substring(f from '^[0-9]+')::oid AS fn, regexp_replace(f, '^[0-9]+', 'N') AS suffix FROM dirs, LATERAL pg_ls_dir(d, true, false) f WHERE f ~ '^[0-9]+' AND (pg_stat_file(d || '/' || f, true)).size > 0)
SELECT suffix, count(*) AS orphan_files FROM files WHERE NOT EXISTS (SELECT 1 FROM pg_class c WHERE pg_relation_filenode(c.oid) = fn) GROUP BY 1 ORDER BY 1;
