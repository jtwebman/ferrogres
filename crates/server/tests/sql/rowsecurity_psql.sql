-- psql's \d and \dp on tables with row-level security (P1-108).
CREATE ROLE regress_rls_dave;
CREATE TABLE uaccount (pguser name primary key, seclv int);
CREATE TABLE document (did int primary key, cid int, dlevel int not null, dauthor name, dtitle text);
ALTER TABLE document ENABLE ROW LEVEL SECURITY;
CREATE POLICY p1 ON document AS PERMISSIVE
    USING (dlevel <= (SELECT seclv FROM uaccount WHERE pguser = current_user));
CREATE POLICY p2r ON document AS RESTRICTIVE TO regress_rls_dave
    USING (cid <> 44 AND cid < 50);
CREATE POLICY p1r ON document AS RESTRICTIVE TO regress_rls_dave
    USING (cid <> 44);
CREATE POLICY p3 ON document FOR INSERT WITH CHECK (dauthor = current_user);
CREATE POLICY p4 ON document FOR UPDATE USING (true) WITH CHECK (did > 0);
\dp
\d document
\d+ document
ALTER TABLE document FORCE ROW LEVEL SECURITY;
\d document
ALTER TABLE document DISABLE ROW LEVEL SECURITY;
\d document
CREATE TABLE t2 (a int);
ALTER TABLE t2 ENABLE ROW LEVEL SECURITY;
\d t2
SELECT * FROM pg_policies ORDER BY policyname;
