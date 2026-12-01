-- P1-46 / P1-62: range and multirange types, CREATE TYPE (enum, range,
-- composite, shell), ALTER TYPE ... ADD/RENAME VALUE, DROP TYPE. Compared
-- with stock statement by statement (catalog rows through regtype/regproc
-- casts, so OIDs don't show). `/* folded */`: stock raises the error while
-- folding constants, before RowDescription (P1-25); the test leaves these out.

-- ranges: literals, constructors, canonicalization
select '[1,5)'::int4range, '(1,5]'::int4range, '[1,5]'::int4range, '(1,5)'::int4range;
select '(,)'::int4range, '[,5)'::int4range, '[3,)'::int4range, 'empty'::int4range, '[2,2)'::int4range;
select int4range(1,5), int4range(1,5,'[]'), int4range(null,5), int4range(5,null,'(]'), int4range(3,3,'[]');
select int8range(1,5,'(]'), daterange('2020-01-01','2020-02-01','[]'), tsrange('2020-01-01 10:00','2020-01-02');
select '[1,0)'::int4range;
select int4range(5,1) /* folded */;
select int4range(1,5,'x') /* folded */;
select int4range(1,5,null) /* folded */;
select '[1,2'::int4range, '1,2)'::int4range, '[1;2)'::int4range, '[1,2),'::int4range, '[a,b)'::int4range;
select ' [ 1 , 5 ) '::int4range, 'EMPTY'::int4range, ' empty x'::int4range;
select '[2147483647,2147483647]'::int4range;
select '(2147483646,2147483647]'::int4range;
select '[infinity,infinity]'::daterange, '(-infinity,2020-01-01)'::daterange;
-- accessors
select lower('[1,5)'::int4range), upper('[1,5)'::int4range), isempty('[1,5)'::int4range), isempty('empty'::int4range);
select lower_inc('[1,5)'::int4range), upper_inc('[1,5)'::int4range), lower_inf('(,5)'::int4range), upper_inf('[1,)'::int4range);
select lower('empty'::int4range), upper('(,)'::int4range), lower_inc('empty'::int4range);
-- operators
select '[1,5)'::int4range = '[1,5)'::int4range, '[1,5)'::int4range <> '[1,6)'::int4range;
select '[1,5)'::int4range < '[1,6)'::int4range, '[1,5)'::int4range >= 'empty'::int4range;
select '[1,5)'::int4range && '[4,9)'::int4range, '[1,5)'::int4range && '[5,9)'::int4range;
select '[1,9)'::int4range @> '[2,3)'::int4range, '[2,3)'::int4range <@ '[1,9)'::int4range, '[1,9)'::int4range @> 5, 5 <@ '[1,9)'::int4range;
select '[1,5)'::int4range << '[5,9)'::int4range, '[5,9)'::int4range >> '[1,5)'::int4range;
select '[1,5)'::int4range &< '[3,9)'::int4range, '[1,5)'::int4range &> '[0,3)'::int4range;
select '[1,5)'::int4range -|- '[5,9)'::int4range, '[1,5)'::int4range -|- '[6,9)'::int4range;
select '[1,5)'::int4range + '[5,9)'::int4range, '[1,5)'::int4range * '[3,9)'::int4range, '[1,9)'::int4range - '[1,3)'::int4range;
select '[1,5)'::int4range + '[6,9)'::int4range /* folded */;
select '[1,9)'::int4range - '[3,5)'::int4range /* folded */;
select range_merge('[1,3)'::int4range, '[6,9)'::int4range);
select range_merge_from_multirange('{[1,3),[6,9)}'::int4multirange);
select * from range_minus_multi('[1,9)'::int4range, '[3,5)'::int4range);
select * from range_minus_multi('[1,5)'::int4range, '[8,9)'::int4range);
select * from range_minus_multi('[1,5)'::int4range, '[0,9)'::int4range);
-- multiranges
select '{}'::int4multirange, '{[1,3),[5,7)}'::int4multirange, '{[5,7),[1,3),[3,5)}'::int4multirange, '{empty,[1,2)}'::int4multirange;
select int4multirange(), int4multirange(int4range(1,3)), int4multirange(int4range(1,3), int4range(2,6), int4range(10,11));
select '{[1,3)'::int4multirange, '[1,3)}'::int4multirange, '{[1,3),}'::int4multirange, '{[1,3) x}'::int4multirange, '{[1,3)}x'::int4multirange;
select '{[1,5)}'::int4multirange + '{[7,9)}'::int4multirange, '{[1,9)}'::int4multirange - '{[3,5)}'::int4multirange, '{[1,5),[7,9)}'::int4multirange * '{[3,8)}'::int4multirange;
select '{[1,5),[7,9)}'::int4multirange @> 7, 7 <@ '{[1,5),[7,9)}'::int4multirange, '{[1,5),[7,9)}'::int4multirange @> '[8,9)'::int4range;
select '{[1,5),[7,9)}'::int4multirange && '[4,8)'::int4range, '[4,8)'::int4range && '{[1,5),[7,9)}'::int4multirange;
select '{[1,5),[7,9)}'::int4multirange << '[10,11)'::int4range, '{[1,5),[7,9)}'::int4multirange -|- '[9,11)'::int4range;
select lower('{[1,5),[7,9)}'::int4multirange), upper('{[1,5),[7,9)}'::int4multirange), isempty('{}'::int4multirange);
select * from unnest('{[1,5),[7,9)}'::int4multirange);
select * from multirange_minus_multi('{[1,5)}'::int4multirange, '{[1,5)}'::int4multirange);
select '{[1,5)}'::int4multirange = '{[1,5)}'::int4multirange, '{[1,5)}'::int4multirange < '{[1,6)}'::int4multirange;
select int4range(1,5)::int4multirange;
-- range columns
create table rt (id int, r int4range, m int4multirange, d daterange);
insert into rt values (1, '[1,5)', '{[1,3),[5,7)}', '[2020-01-01,2020-02-01)'), (2, 'empty', '{}', '(,)'), (3, null, null, null), (4, '[3,)', int4multirange(int4range(1,2),int4range(8,9)), 'empty');
select * from rt order by id;
select id from rt where r @> 4 order by id;
select id from rt where r && '[0,2)' order by id;
select id, r from rt order by r;
select count(*), count(distinct r) from rt;
select r, count(*) from rt group by r order by r;
update rt set r = int4range(lower(r), upper(r) + 1) where id = 1;
select id, r from rt where id = 1;
-- aggregates
select range_agg(r) from rt;
select range_agg(m) from rt;
select range_intersect_agg(r) from rt where id in (1, 4);
select range_intersect_agg(m) from rt where id in (1, 4);
select range_agg(r) from rt where false;
drop table rt;

-- enum types
create type mood as enum ('sad', 'ok', 'happy');
select 'sad'::mood, 'ok'::mood < 'happy'::mood, 'happy'::mood > 'sad'::mood, 'ok'::mood = 'ok'::mood, 'ok'::mood <> 'ok'::mood;
select 'meh'::mood;
select enum_first(null::mood), enum_last(null::mood), enum_range(null::mood), enum_range('ok'::mood, null), enum_range(null, 'ok'::mood), enum_range('ok'::mood, 'happy'::mood);
select enum_range('happy'::mood, 'sad'::mood);
select enum_range(null::mood, null);
select '{sad,happy}'::mood[], array['ok'::mood, 'sad'];
create table moods (who text, m mood);
insert into moods values ('a', 'happy'), ('b', 'sad'), ('c', 'ok'), ('d', null);
select * from moods order by m;
select * from moods order by m desc;
select m, count(*) from moods group by m order by m;
select min(m), max(m) from moods;
select * from moods where m > 'sad' order by who;
alter type mood add value 'ecstatic';
alter type mood add value 'bored' before 'ok';
alter type mood add value 'meh' after 'sad';
alter type mood add value 'ok';
alter type mood add value if not exists 'ok';
alter type mood add value 'x' before 'nope';
alter type mood rename value 'meh' to 'so-so';
alter type mood rename value 'nope' to 'x';
alter type mood rename value 'sad' to 'ok';
select enum_range(null::mood);
select enumlabel, enumsortorder from pg_enum where enumtypid = 'mood'::regtype order by enumsortorder;
alter type moods add value 'x';
create type mood as enum ('a');
create type mood2 as enum ('a', 'b', 'a');
create type mood3 as enum ();
select enum_range(null::mood3);
select enum_first(null::mood3);
select typname, typtype, typcategory, typlen, typbyval, typalign, typstorage, typinput::regproc, typoutput::regproc, typreceive::regproc, typsend::regproc, typelem::regtype, typarray::regtype, typisdefined, typrelid, typbasetype from pg_type where typname in ('mood', '_mood') order by typname;
select 'meh'::regtype;
select 'mood'::regtype, 'mood[]'::regtype, '_mood'::regtype;
-- drop with dependencies
drop type mood;
drop type _mood;
drop type mood cascade;
select * from moods;
drop table moods;
drop type mood3;
drop type if exists mood3;
drop type mood3;

-- range types
create type float8range as range (subtype = float8, subtype_diff = float8mi);
create type textrange as range (subtype = text, collation = "C");
select float8range(1.5, 2.5), float8range(1.5, 2.5, '[]'), '[1,2)'::float8range, 1.7 <@ float8range(1, 2);
select textrange('a', 'c'), '[a,c)'::textrange @> 'b'::text, textrange('c', 'a') /* folded */;
select '{[a,b),[d,f]}'::textmultirange, textmultirange(textrange('a','b'), textrange('b','c')), float8multirange(float8range(1,2));
select textrange('a','c') + textrange('c','e'), float8range(1,5) * float8range(3,9);
create table frt (r float8range, t textrange);
insert into frt values ('[1,2)', '[a,b)'), ('(,5]', 'empty'), (null, '(,)');
select * from frt;
select r, t from frt where r @> 1.5;
select typname, typtype, typcategory, typlen, typbyval, typalign, typstorage, typinput::regproc, typanalyze::regproc, typelem::regtype, typarray::regtype from pg_type where typname in ('float8range', '_float8range', 'float8multirange', '_float8multirange', 'textrange', 'textmultirange') order by typname;
select rngtypid::regtype, rngsubtype::regtype, rngmultitypid::regtype, rngcollation, rngcanonical::regproc, rngsubdiff::regproc, rngconstruct2::regproc, rngmltconstruct2::regproc from pg_range where rngtypid in ('float8range'::regtype, 'textrange'::regtype) order by 1;
select proname, pronargs, prorettype::regtype, proargtypes::regtype[], provariadic::regtype, proisstrict, provolatile, prosrc from pg_proc where proname in ('float8range', 'float8multirange') order by proname, pronargs;
select castsource::regtype, casttarget::regtype, castfunc::regproc, castcontext, castmethod from pg_cast where castsource = 'float8range'::regtype;
select float8range(1,2)::float8multirange;
-- errors
create type r1 as range (subtype = int4, collation = "C");
create type r2 as range (subtype = int4, subtype_diff = nonesuch);
create type r3 as range (subtype_opclass = int4_ops);
create type r4 as range (subtype = record);
create type r5 as range (subtype = int4, bogus = 1);
create type r6 as range (subtype = int4, subtype = int8);
create type r7 as range (subtype = point);
create type r8 as range (subtype = int4, canonical = float8mi);
create type float8range as range (subtype = float8);
create type r9 as range (subtype = int4, multirange_type_name = r9);
create type r10 as range (subtype = int4, multirange_type_name = int4range);
drop type float8range;
drop type float8multirange;
drop type _float8range;
drop table frt;
drop type float8range cascade;
drop type textrange;
select typname from pg_type where typname ~ '(float8|text)(multi)?range';
select count(*) from pg_range where rngsubtype = 'float8'::regtype;
select count(*) from pg_proc where proname in ('float8range', 'float8multirange', 'textrange');

-- shell and composite types
create type shelly;
select typname, typtype, typisdefined, typlen, typinput::regproc from pg_type where typname = 'shelly';
create type shelly;
create type shelly as enum ('a');
drop type shelly;
create type cmp as (a int, b text, c int4range);
select relkind, relnatts, relam, reltoastrelid, relpersistence, relhasindex from pg_class where relname = 'cmp';
select attname, atttypid::regtype, attnum from pg_attribute where attrelid = 'cmp'::regclass and attnum > 0 order by attnum;
select typname, typtype, typcategory, typrelid = 'cmp'::regclass as relmatch, typinput::regproc, typarray::regtype from pg_type where typname in ('cmp', '_cmp') order by typname;
create type cmp as (x int);
create table cmp (x int);
create type cmp2 as (a int, a text);
create type cmp3 as (a nosuchtype);
create table usescmp (c cmp);
drop type cmp;
drop table usescmp;
drop type cmp;
select count(*) from pg_class where relname = 'cmp';
select count(*) from pg_type where typname in ('cmp', '_cmp');
create table tbl_t (a int);
drop type tbl_t;
drop type _tbl_t;
drop table tbl_t;
create type _arrname as enum ('x');
create type arrname as enum ('y');
select typname, typelem::regtype from pg_type where typname like '%arrname' order by typname;
drop type arrname;
drop type _arrname;
