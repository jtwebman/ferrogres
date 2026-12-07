-- Every amcheck function on the relations of amcheck_corrupt.sql.
select c.relname, bt_index_check(c.oid, false)
  from pg_class c where relname like 'ac\_%' and relkind = 'i' order by 1;
select bt_index_check('ac_ok', true, true), bt_index_parent_check('ac_ok', true, true, true);
select bt_index_check('ac_order');
select bt_index_parent_check('ac_order');
select bt_index_check('ac_hikey');
select bt_index_check('ac_lplen');
select bt_index_check('ac_zero');
select bt_index_check('ac_sib');
select bt_index_parent_check('ac_sib');
select bt_index_check('ac_dead');
select bt_index_check('ac_dead', true);
select bt_index_parent_check('ac_dead', true);
select bt_index_check('ac_down');
select bt_index_parent_check('ac_down');
select bt_index_check('ac_level');
select bt_index_parent_check('ac_text', true, true);
select bt_index_parent_check('ac_post', true, true);
select bt_index_parent_check('ac_text');
select bt_index_check('ac_post');
