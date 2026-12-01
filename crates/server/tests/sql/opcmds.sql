-- P1-63: CREATE/ALTER/DROP OPERATOR, OPERATOR CLASS, OPERATOR FAMILY. Compared
-- with stock statement by statement (catalog rows through reg* casts, so OIDs
-- don't show).


create function opt_opn(oid) returns text language sql stable as
  $$ select case when $1 = 0 then '-' else (select oprname || '(' || oprleft::regtype || ',' || oprright::regtype || ')' from pg_operator where oid = $1) end $$;
create function opt_fn(oid) returns text language sql stable as
  $$ select proname::text from pg_proc where oid = $1 $$;

create function opt_eq(int4, int4) returns bool language sql immutable as 'select $1 = $2';
create function opt_ne(int4, int4) returns bool language sql immutable as 'select $1 <> $2';
create function opt_lt(int4, int4) returns bool language sql immutable as 'select $1 < $2';
create function opt_gt(int4, int4) returns bool language sql immutable as 'select $1 > $2';
create function opt_le(int4, int4) returns bool language sql immutable as 'select $1 <= $2';
create function opt_ge(int4, int4) returns bool language sql immutable as 'select $1 >= $2';
create function opt_plus(int4, int4) returns int4 language sql immutable as 'select $1 + $2 + 1000';
create function opt_neg(int4) returns int4 language plpgsql immutable as $$ begin return -$1 - 1; end $$;
create function opt_cmp(int4, int4) returns int4 language sql immutable as 'select case when $1 < $2 then -1 when $1 > $2 then 1 else 0 end';

-- basic operators, used in expressions
create operator +++ (leftarg = int4, rightarg = int4, function = opt_plus, commutator = +++);
create operator ~~~ (rightarg = int4, procedure = opt_neg);
select 1 +++ 2, ~~~ 5, (3 +++ 4) +++ 5;
select oprname, oprkind, oprcanmerge, oprcanhash, oprleft::regtype, oprright::regtype, oprresult::regtype,
       opt_opn(oprcom), opt_opn(oprnegate), oprcode::regproc, oprrest::regproc, oprjoin::regproc
  from pg_operator where oprnamespace = 'public'::regnamespace order by oprname;

-- commutator / negator, with shell operators
create operator === (leftarg = int4, rightarg = int4, function = opt_eq, commutator = ===, negator = !==,
                     restrict = eqsel, join = eqjoinsel, hashes, merges);
select oprname, oprcode::regproc, oprresult::regtype, opt_opn(oprcom), opt_opn(oprnegate), oprcanmerge, oprcanhash
  from pg_operator where oprnamespace = 'public'::regnamespace and oprname in ('===', '!==') order by oprname;
create operator !== (leftarg = int4, rightarg = int4, function = opt_ne, negator = ===);
select oprname, oprcode::regproc, oprresult::regtype, opt_opn(oprcom), opt_opn(oprnegate)
  from pg_operator where oprnamespace = 'public'::regnamespace and oprname in ('===', '!==') order by oprname;
select 1 === 1, 1 !== 1, 1 === 2;

-- a commutator pair made in two steps
create operator <<< (leftarg = int4, rightarg = int4, function = opt_lt);
create operator >>> (leftarg = int4, rightarg = int4, function = opt_gt, commutator = <<<);
select oprname, opt_opn(oprcom) from pg_operator where oprname in ('<<<', '>>>') and oprnamespace = 'public'::regnamespace order by 1;
create operator <<= (leftarg = int4, rightarg = int4, function = opt_le, negator = >>>);
select oprname, opt_opn(oprnegate) from pg_operator where oprname in ('<<=', '>>>') and oprnamespace = 'public'::regnamespace order by 1;
create operator >>= (leftarg = int4, rightarg = int4, function = opt_ge, negator = <<<);
select oprname, opt_opn(oprnegate) from pg_operator where oprname in ('>>=', '<<<') and oprnamespace = 'public'::regnamespace order by 1;

-- dependencies
select d.deptype, d.refclassid::regclass as cls,
       case d.refclassid when 'pg_namespace'::regclass then d.refobjid::regnamespace::text
                         when 'pg_type'::regclass then d.refobjid::regtype::text
                         when 'pg_proc'::regclass then opt_fn(d.refobjid) end as ref
  from pg_depend d where d.classid = 'pg_operator'::regclass and d.objid = (select oid from pg_operator where oprname = '+++')
 order by 1, 2, 3;
select count(*) from pg_shdepend where classid = 'pg_operator'::regclass;

-- errors
create operator #%# (leftarg = int8, procedure = factorial);
create operator ## (leftarg = path, rightarg = path, function = path_inter, commutator = ##, bogus = 1);
create operator !=- (rightarg = int8, procedure = factorial);
create operator => (rightarg = int8, procedure = factorial);
create operator "bad name" (rightarg = int8, procedure = factorial);
create operator @@@ (rightarg = int8);
create operator @@@ (procedure = factorial);
create operator @@@ (leftarg = setof int8, rightarg = int8, procedure = factorial);
create operator @@@ (rightarg = int8, procedure = nosuchfn);
create operator @@@ (rightarg = nosuchtype, procedure = factorial);
create operator +++ (leftarg = int4, rightarg = int4, function = opt_plus);
create operator ==== (leftarg = int4, rightarg = int4, function = opt_eq, negator = ====);
create operator ==== (leftarg = int4, rightarg = int4, function = opt_eq, commutator = <<);
create operator ==== (leftarg = int4, rightarg = int4, function = opt_eq, negator = <<);
create operator ==== (leftarg = int4, rightarg = int4, function = opt_eq, commutator = =);
create operator ==== (leftarg = int4, rightarg = int4, function = opt_eq, negator = <>);
create operator ==== (leftarg = int4, rightarg = int4, function = opt_plus, restrict = eqsel);
create operator ==== (leftarg = int4, rightarg = int4, function = opt_plus, hashes);
create operator ==== (leftarg = int4, rightarg = int4, function = opt_eq, restrict = nosuchsel);
create operator ==== (leftarg = int4, rightarg = int4, function = opt_eq, restrict = opt_eq);
create operator @@@ (rightarg = int8, procedure = factorial, commutator = @@@);
create operator @@@ (rightarg = int8, procedure = factorial, join = eqjoinsel);
select 1 @@ 2;

-- ALTER OPERATOR
create operator <=> (leftarg = int4, rightarg = int4, function = opt_cmp);
alter operator <=> (int4, int4) set (restrict = eqsel, join = eqjoinsel);
alter operator <=> (int4, int4) set (restrict = none);
alter operator <=> (int4, int4) set (merges = true, hashes = true);
alter operator <=> (int4, int4) set (merges = false);
alter operator <=> (int4, int4) set (function = opt_cmp);
alter operator <=> (int4, int4) set (leftarg = int8);
alter operator <=> (int4, int4) set (nosuch = 1);
alter operator <=> (int4, int4) set (commutator = <=>);
alter operator === (int4, int4) set (commutator = !==);
alter operator === (int4, int4) set (negator = ===);
alter operator <=> (int4, int8) set (hashes);
select oprname, oprcanmerge, oprcanhash, oprrest::regproc, oprjoin::regproc, opt_opn(oprcom) from pg_operator
  where oprname = '<=>' and oprnamespace = 'public'::regnamespace;
create operator <?> (leftarg = int4, rightarg = int4, function = opt_eq);
alter operator <?> (int4, int4) set (negator = <=>);
alter operator <?> (int4, int4) set (commutator = <?>);

-- owner, schema
create role opt_user;
alter operator <=> (int4, int4) owner to opt_user;
select oprname, oprowner::regrole from pg_operator where oprname = '<=>' and oprnamespace = 'public'::regnamespace;
select count(*) from pg_shdepend where classid = 'pg_operator'::regclass;
alter operator <=> (int4, int4) owner to postgres;
alter operator <=> (int4, int4) set schema information_schema;
select oprname, oprnamespace::regnamespace from pg_operator where oprname = '<=>';
select 1 <=> 2;
select 1 operator(information_schema.<=>) 2;
alter operator information_schema.<=> (int4, int4) set schema public;
alter operator <=> (int4, int4) set schema nosuch;
alter operator nosuch.<=> (int4, int4) set schema public;

-- DROP OPERATOR, dependencies
drop operator <?> (int4, int4);
drop operator <?> (int4, int4);
drop operator if exists <?> (int4, int4);
drop operator if exists <?> (int4, nosuchtype);
drop operator if exists nosuch.<?> (int4, int4);
drop operator <=> (int4, nosuchtype);
drop function opt_cmp(int4, int4);
drop operator <=> (int4, int4);
drop function opt_cmp(int4, int4);
drop operator === (int4, int4);
select oprname, opt_opn(oprcom), opt_opn(oprnegate) from pg_operator where oprname = '!==' and oprnamespace = 'public'::regnamespace;
drop operator !== (int4, int4), +++ (int4, int4), ~~~ (none, int4);
select oprname from pg_operator where oprnamespace = 'public'::regnamespace order by 1;
drop function opt_plus(int4, int4);
select oprname from pg_operator where oprnamespace = 'public'::regnamespace order by 1;
create operator +++ (leftarg = int4, rightarg = int4, function = opt_eq);
drop function opt_eq(int4, int4) cascade;
select oprname from pg_operator where oprnamespace = 'public'::regnamespace order by 1;
drop operator <<< (int4, int4), >>> (int4, int4), <<= (int4, int4), >>= (int4, int4);
drop function opt_ne(int4, int4);
drop function opt_lt(int4, int4);
drop function opt_gt(int4, int4);
drop function opt_le(int4, int4);
drop function opt_ge(int4, int4);
drop function opt_neg(int4);

-- operator families and classes: hash
create function opt_hash(int4, int8) returns int8 language sql strict immutable as 'select $1 + $2';
create function opt_hash1(int4) returns int4 language sql strict immutable as 'select $1';
create function opt_hashtext(text, int8) returns int8 language sql strict immutable as 'select length(coalesce($1, ''''))::int8';
create operator class opt_int4_ops for type int4 using hash as
    operator 1 =,
    function 2 opt_hash(int4, int8);
create operator class opt_text_ops for type text using hash as
    operator 1 =,
    function 2 opt_hashtext(text, int8);
create operator class opt_int4_ops for type int4 using hash as operator 1 =;
create operator class opt_int4_ops2 default for type int4 using hash as operator 1 =, function 1 opt_hash1(int4);
create operator class opt_int4_ops3 default for type int4 using hash as operator 1 =;
create operator class opt_bad for type int4 using hash as operator 2 =;
create operator class opt_bad for type int4 using hash as operator 1 <;
create operator class opt_bad for type int4 using hash as operator 1 = , operator 1 =;
create operator class opt_bad for type int4 using hash as function 1 opt_hash(int4, int8);
create operator class opt_bad for type int4 using hash as function 2 opt_hash1(int4);
create operator class opt_bad for type int4 using hash as function 4 opt_hash1(int4);
create operator class opt_bad for type int4 using hash as storage int8;
create operator class opt_bad for type int4 using nosuchmethod as operator 1 =;
create operator class opt_bad for type nosuchtype using hash as operator 1 =;
create operator class opt_bad for type int4 using hash family nosuchfam as operator 1 =;
create operator class opt_bad for type int4 using hash as function 1 nosuchfn(int4);
create operator class opt_bad for type int4 using hash as function 1 (int4, int8, text) opt_hash1(int4);
select opcname, opcmethod::regclass is null as x, opcintype::regtype, opcdefault, opckeytype::regtype, opcfamily::regclass is null as y
  from pg_opclass where opcnamespace = 'public'::regnamespace order by 1;
select opfname, opfmethod from pg_opfamily where opfnamespace = 'public'::regnamespace order by 1;
select amopfamily::regclass is null as x, amoplefttype::regtype, amoprighttype::regtype, amopstrategy, amoppurpose, opt_opn(amopopr), amopsortfamily
  from pg_amop where amopfamily in (select oid from pg_opfamily where opfnamespace = 'public'::regnamespace) order by opt_opn(amopopr), amopstrategy;
select amproclefttype::regtype, amprocrighttype::regtype, amprocnum, opt_fn(amproc)
  from pg_amproc where amprocfamily in (select oid from pg_opfamily where opfnamespace = 'public'::regnamespace) order by amprocnum, opt_fn(amproc);
select d.classid::regclass, d.deptype, d.refclassid::regclass,
       case d.refclassid when 'pg_namespace'::regclass then d.refobjid::regnamespace::text
                         when 'pg_type'::regclass then d.refobjid::regtype::text
                         when 'pg_proc'::regclass then opt_fn(d.refobjid)
                         when 'pg_operator'::regclass then opt_opn(d.refobjid)
                         when 'pg_opclass'::regclass then (select opcname from pg_opclass where oid = d.refobjid)
                         when 'pg_opfamily'::regclass then (select opfname from pg_opfamily where oid = d.refobjid) end as ref
  from pg_depend d
 where (d.classid = 'pg_opclass'::regclass and d.objid in (select oid from pg_opclass where opcnamespace = 'public'::regnamespace))
    or (d.classid = 'pg_opfamily'::regclass and d.objid in (select oid from pg_opfamily where opfnamespace = 'public'::regnamespace))
    or (d.classid in ('pg_amop'::regclass, 'pg_amproc'::regclass))
       and d.objid in (select oid from pg_amop where amopfamily in (select oid from pg_opfamily where opfnamespace = 'public'::regnamespace)
                       union select oid from pg_amproc where amprocfamily in (select oid from pg_opfamily where opfnamespace = 'public'::regnamespace))
 order by 1, 2, 3, 4;
select 1 = 1, 'a' = 'a';

-- btree
create function opt_cmp_text(text, text) returns int4 language sql immutable as 'select 0';
create operator +++ (leftarg = int4, rightarg = int4, function = opt_hash1);
create operator class opt_int4_bt for type int4 using btree as
    operator 1 <, operator 2 <=, operator 3 =, operator 4 >=, operator 5 >,
    function 1 btint4cmp(int4, int4);
create operator class opt_int4_bt2 default for type int4 using btree as
    operator 1 <, operator 2 <=, operator 3 =, operator 4 >=, operator 5 >,
    function 1 btint4cmp(int4, int4);
create operator class opt_int4_bt3 default for type int4 using btree as
    operator 1 <, operator 2 <=, operator 3 =, operator 4 >=, operator 5 >,
    function 1 btint4cmp(int4, int4);
create operator class opt_bt_bad for type int4 using btree as operator 6 <;
create operator class opt_bt_bad for type int4 using btree as operator 1 <, function 1 opt_hash1(int4);
create operator class opt_bt_bad for type int4 using btree as operator 1 <, function 1 opt_cmp_text(text, text);
create operator class opt_bt_bad for type int4 using btree as operator 1 <, function 7 btint4cmp(int4, int4);
create operator class opt_bt_bad for type int4 using btree as operator 1 +++(int4, int4);
create operator class opt_bt_bad for type int4 using btree as operator 1 < for order by opt_int4_bt;
create operator family opt_fam using btree;
create operator family opt_fam using btree;
create operator family opt_fam using nosuch;
alter operator family opt_fam using btree add
    operator 1 <(int4, int8), operator 2 <=(int4, int8), operator 3 =(int4, int8), operator 4 >=(int4, int8), operator 5 >(int4, int8),
    function 1 btint48cmp(int4, int8);
alter operator family opt_fam using btree add operator 1 <(int4, int8);
alter operator family opt_fam using btree add operator 6 <(int4, int8);
alter operator family opt_fam using btree add operator 1 <;
alter operator family opt_fam using btree add storage int4;
alter operator family opt_fam using btree add function 1 btint4cmp(int4, int4), operator 1 <(int4, int4), operator 3 =(int4, int4);
alter operator family opt_fam using btree add function 2 btint4sortsupport(internal);
alter operator family opt_fam using btree add function 1 btint4cmp(int4, int4);
select amoplefttype::regtype, amoprighttype::regtype, amopstrategy, opt_opn(amopopr)
  from pg_amop where amopfamily = (select oid from pg_opfamily where opfname = 'opt_fam') order by 1, 2, 3;
select amproclefttype::regtype, amprocrighttype::regtype, amprocnum, opt_fn(amproc)
  from pg_amproc where amprocfamily = (select oid from pg_opfamily where opfname = 'opt_fam') order by 1, 2, 3;
alter operator family opt_fam using btree drop operator 1 (int4, int8);
alter operator family opt_fam using btree drop operator 1 (int4, int8);
alter operator family opt_fam using btree drop function 1 (int4, int4);
alter operator family opt_fam using btree drop function 1 (int4, int4);
alter operator family opt_fam using btree drop operator 3 (int4, int4);
create operator class opt_fam_ops for type int4 using btree family opt_fam as operator 1 <, operator 3 =, function 1 btint4cmp(int4, int4);
alter operator family opt_fam using btree drop operator 1 (int4, int4);
alter operator family opt_fam using btree drop function 1 (int4, int4);
select amoplefttype::regtype, amoprighttype::regtype, amopstrategy, opt_opn(amopopr)
  from pg_amop where amopfamily = (select oid from pg_opfamily where opfname = 'opt_fam') order by 1, 2, 3;
select d.deptype, d.refclassid::regclass,
       case d.refclassid when 'pg_opclass'::regclass then (select opcname from pg_opclass where oid = d.refobjid)
                         when 'pg_opfamily'::regclass then (select opfname from pg_opfamily where oid = d.refobjid)
                         when 'pg_operator'::regclass then opt_opn(d.refobjid)
                         when 'pg_type'::regclass then d.refobjid::regtype::text
                         when 'pg_proc'::regclass then opt_fn(d.refobjid) end as ref
  from pg_depend d
 where d.classid = 'pg_amop'::regclass and d.objid in (select oid from pg_amop where amopfamily = (select oid from pg_opfamily where opfname = 'opt_fam'))
 order by 1, 2, 3;

-- renames, owner, schema
create role opt_user;
alter operator class opt_fam_ops using btree rename to opt_fam_ops2;
alter operator class opt_fam_ops2 using btree rename to opt_int4_bt;
alter operator class nosuch using btree rename to x;
alter operator class opt_fam_ops2 using nosuch rename to x;
alter operator family opt_fam using btree rename to opt_fam2;
alter operator family opt_fam2 using btree rename to opt_fam;
alter operator class opt_fam_ops2 using btree owner to opt_user;
alter operator family opt_fam using btree owner to opt_user;
select opcname, opcowner::regrole from pg_opclass where opcnamespace = 'public'::regnamespace order by 1;
select opfname, opfowner::regrole from pg_opfamily where opfnamespace = 'public'::regnamespace order by 1;
alter operator class opt_fam_ops2 using btree set schema information_schema;
alter operator family opt_fam using btree set schema information_schema;
select opcname, opcnamespace::regnamespace from pg_opclass where opcname = 'opt_fam_ops2';
select opfname, opfnamespace::regnamespace from pg_opfamily where opfname = 'opt_fam';
alter operator family information_schema.opt_fam using btree set schema public;
alter operator class information_schema.opt_fam_ops2 using btree set schema public;
select count(*) from pg_shdepend where classid in ('pg_opclass'::regclass, 'pg_opfamily'::regclass);

-- drops
drop operator class opt_fam_ops2 using btree;
drop operator class opt_fam_ops2 using btree;
drop operator class if exists opt_fam_ops2 using btree;
drop operator class if exists nosuch.opt_fam_ops2 using btree;
drop operator class opt_int4_bt using nosuch;
drop operator family opt_fam using btree;
drop operator family opt_fam using btree;
drop operator family if exists opt_fam using btree;
drop operator family if exists nosuch.opt_fam using btree;
create operator family opt_fam using btree;
alter operator family opt_fam using btree add operator 1 <(int4, int8), function 1 btint48cmp(int4, int8);
drop operator class opt_int4_bt using btree;
drop operator family opt_int4_bt using btree cascade;
drop operator family opt_fam using btree cascade;
select opfname from pg_opfamily where opfnamespace = 'public'::regnamespace order by 1;
select opcname from pg_opclass where opcnamespace = 'public'::regnamespace order by 1;
select count(*) from pg_amop where amopfamily not in (select oid from pg_opfamily);
select count(*) from pg_amproc where amprocfamily not in (select oid from pg_opfamily);
drop function opt_hash(int4, int8);
drop operator class opt_int4_ops using hash cascade;
drop operator family opt_int4_ops using hash cascade;
drop function opt_hash(int4, int8);
drop operator class opt_int4_ops2 using hash;
drop function opt_hash1(int4);

-- permissions
create role opt_plain;
set role opt_plain;
create operator ### (rightarg = int8, procedure = factorial);
create operator class opt_plain_ops for type int4 using hash as operator 1 =;
create operator family opt_plain_fam using hash;
reset role;
grant create on schema public to opt_plain;
set role opt_plain;
create operator ### (rightarg = int8, procedure = factorial);
create operator class opt_plain_ops for type int4 using hash as operator 1 =;
create operator family opt_plain_fam using hash;
alter operator ### (none, int8) set (hashes);
alter operator ### (none, int8) owner to opt_user;
drop operator ### (none, int8);
reset role;
create operator ### (rightarg = int8, procedure = factorial);
set role opt_plain;
drop operator ### (none, int8);
alter operator ### (none, int8) set schema information_schema;
reset role;
drop operator ### (none, int8);
revoke create on schema public from opt_plain;
drop role opt_plain;
drop role opt_user;
