-- P1-382: btree opclasses whose support function 1 is PL/pgSQL or SQL:
-- ORDER BY USING, GROUP BY/DISTINCT sorts, merge join, window, cursors.
-- (Index builds and scans on such an opclass are not supported yet.)
create function pl_lt(a int, b int) returns bool language plpgsql immutable as $$begin return a < b; end$$;
create function pl_le(a int, b int) returns bool language plpgsql immutable as $$begin return a <= b; end$$;
create function pl_eq(a int, b int) returns bool language plpgsql immutable as $$begin return a = b; end$$;
create function pl_ge(a int, b int) returns bool language plpgsql immutable as $$begin return a >= b; end$$;
create function pl_gt(a int, b int) returns bool language plpgsql immutable as $$begin return a > b; end$$;
create operator <^ (leftarg = int, rightarg = int, function = pl_lt, commutator = >^, negator = >=^);
create operator >^ (leftarg = int, rightarg = int, function = pl_gt, commutator = <^, negator = <=^);
create operator <=^ (leftarg = int, rightarg = int, function = pl_le, commutator = >=^, negator = >^);
create operator >=^ (leftarg = int, rightarg = int, function = pl_ge, commutator = <=^, negator = <^);
create operator =^ (leftarg = int, rightarg = int, function = pl_eq, commutator = =^, merges);
create function pl_cmp(a int, b int) returns int as
  $$begin return btint4cmp(a, b); end $$ language plpgsql;
create function sql_cmp(a int, b int) returns int as
  $$select case when a < b then 1 when a > b then -1 else 0 end$$ language sql;
create function null_cmp(a int, b int) returns int as $$select null::int$$ language sql;
create table t(a int);
insert into t select (i * 7919) % 101 from generate_series(1, 300) i;
create table u(b int);
insert into u select i from generate_series(1, 50) i;

create operator family pl_op_family using btree;
create operator class pl_op_class for type int using btree family pl_op_family as
 operator 1 <^, operator 2 <=^, operator 3 =^, operator 4 >=^, operator 5 >^,
 function 1 pl_cmp(int, int);
select a from t order by a using <^ limit 10;
select a from t order by a using >^ limit 10;
select a, count(*) from t group by a order by a using <^ limit 5;
select array_agg(a order by a using <^) from (select a from t limit 20) s;
select a, rank() over (order by a using >^) from (select distinct a from t limit 5) s order by 2, 1;
set enable_hashjoin = off; set enable_nestloop = off;
select count(*) from t join u on t.a =^ u.b;
reset enable_hashjoin; reset enable_nestloop;
-- cursors: each FETCH runs the comparison in its own context
begin;
declare c cursor for select a from t order by a using >^;
fetch 3 from c;
fetch 2 from c;
close c;
declare c2 scroll cursor for select a, count(*) from t group by a order by a using <^;
fetch 2 from c2;
fetch backward 1 from c2;
commit;
drop operator family pl_op_family using btree cascade;

-- an SQL-language comparison function (descending order)
create operator family sql_op_family using btree;
create operator class sql_op_class for type int using btree family sql_op_family as
 operator 1 <^, operator 2 <=^, operator 3 =^, operator 4 >=^, operator 5 >^,
 function 1 sql_cmp(int, int);
select a from t order by a using >^ limit 5;
select a from t order by a using <^ limit 5;
drop operator family sql_op_family using btree cascade;

-- a comparison function that returns NULL
create operator family null_op_family using btree;
create operator class null_op_class for type int using btree family null_op_family as
 operator 1 <^, operator 2 <=^, operator 3 =^, operator 4 >=^, operator 5 >^,
 function 1 null_cmp(int, int);
select a from t order by a using <^ limit 3;
