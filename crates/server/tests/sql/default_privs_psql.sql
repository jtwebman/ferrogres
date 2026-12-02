create role dp_u1;
create role dp_u2;
create schema dpns;
alter default privileges in schema dpns grant select on tables to dp_u2;
alter default privileges grant insert on tables to dp_u1 with grant option;
alter default privileges for role dp_u1 revoke execute on functions from public;
alter default privileges grant usage on types to dp_u2;
alter default privileges grant all on schemas to dp_u2;
alter default privileges in schema dpns grant all on sequences to dp_u1;
\ddp
\ddp dp_u*
\ddp *s
drop role dp_u1;
drop owned by dp_u1;
drop role dp_u1;
drop schema dpns;
\ddp
drop role dp_u2;
drop owned by dp_u2;
drop role dp_u2;
\ddp
