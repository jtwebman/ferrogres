-- P1-155 item 4: rule actions with ON CONFLICT
CREATE TABLE hats (hat_name char(10) primary key, hat_color char(10));
CREATE TABLE hat_data (hat_name char(10), hat_color char(10));
create unique index hat_data_unique_idx
  on hat_data (hat_name COLLATE "C" bpchar_pattern_ops);
CREATE RULE hat_nosert AS ON INSERT TO hats
    DO INSTEAD
    INSERT INTO hat_data VALUES (NEW.hat_name, NEW.hat_color)
        ON CONFLICT (hat_name COLLATE "C" bpchar_pattern_ops) WHERE hat_color = 'green'
        DO NOTHING
        RETURNING *;
SELECT definition FROM pg_rules WHERE tablename = 'hats' ORDER BY rulename;
INSERT INTO hats VALUES ('h7', 'black') RETURNING *;
INSERT INTO hats VALUES ('h7', 'black') RETURNING *;
DROP RULE hat_nosert ON hats;
CREATE RULE hat_nosert_all AS ON INSERT TO hats
    DO INSTEAD
    INSERT INTO hat_data VALUES (NEW.hat_name, NEW.hat_color)
        ON CONFLICT DO NOTHING RETURNING *;
SELECT definition FROM pg_rules WHERE tablename = 'hats' ORDER BY rulename;
DROP RULE hat_nosert_all ON hats;
INSERT INTO hats VALUES ('h7', 'black') RETURNING *;
CREATE RULE hat_upsert AS ON INSERT TO hats
    DO INSTEAD
    INSERT INTO hat_data VALUES (NEW.hat_name, NEW.hat_color)
        ON CONFLICT (hat_name COLLATE "C" bpchar_pattern_ops)
        DO UPDATE SET hat_name = hat_data.hat_name, hat_color = excluded.hat_color
        WHERE excluded.hat_color <> 'forbidden' AND hat_data.* != excluded.*
        RETURNING *;
SELECT definition FROM pg_rules WHERE tablename = 'hats' ORDER BY rulename;
INSERT INTO hats VALUES ('h7', 'black') RETURNING *;
INSERT INTO hats VALUES ('h7', 'white') RETURNING *;
INSERT INTO hats VALUES ('h7', 'forbidden') RETURNING *;
explain (costs off) INSERT INTO hats VALUES ('h8', 'forbidden') RETURNING *;
WITH data(hat_name, hat_color) AS MATERIALIZED (
    VALUES ('h8', 'green'), ('h9', 'blue'), ('h7', 'forbidden'))
INSERT INTO hats SELECT * FROM data RETURNING *;
SELECT * FROM hat_data ORDER BY hat_name;
DROP RULE hat_upsert ON hats;
CREATE RULE hat_confsel AS ON INSERT TO hats
    DO INSTEAD
    INSERT INTO hat_data VALUES (NEW.hat_name, NEW.hat_color)
        ON CONFLICT (hat_name) DO SELECT FOR UPDATE
        WHERE excluded.hat_color <> 'forbidden' AND hat_data.* != excluded.*
        RETURNING *;
SELECT definition FROM pg_rules WHERE tablename = 'hats' ORDER BY rulename;
INSERT INTO hats VALUES ('h7', 'blue');
INSERT INTO hats VALUES ('h7', 'blue') RETURNING *;
INSERT INTO hats VALUES ('h7', 'forbidden') RETURNING *;
DROP RULE hat_confsel ON hats;
DROP TABLE hats, hat_data;
create table wr (a int, b int);
create view wrv as select * from wr x where x.* <> x.*;
select pg_get_viewdef('wrv');
create rule wrr as on insert to wr do instead insert into wr select 1,2 where wr.* <> wr.* ;
select definition from pg_rules where tablename='wr';
