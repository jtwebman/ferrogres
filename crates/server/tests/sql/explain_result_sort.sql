-- P1-399: a Result above a Sort/Limit over an Append deparses its
-- expressions, not "?column?".
create table wra (a int, b text) partition by range (a);
create table wra1 partition of wra for values from (0) to (10);
create table wra2 partition of wra for values from (10) to (20);
create table wrn (a int, b text);
create table wri (a int, b text);
create table wric () inherits (wri);
explain (verbose, costs off) select a+1, random() from wra order by a;
explain (verbose, costs off) select a+1, random() from wra order by a limit 3;
explain (verbose, costs off) select a+1, random() from wrn order by a;
explain (verbose, costs off) select a+1, random() from wrn order by a limit 3;
explain (verbose, costs off) select a+1, random() from wri order by a;
explain (verbose, costs off) select a+1, random() from wri order by a limit 3;
explain (verbose, costs off) select a+1, b || 'x', random() from wra order by b;
