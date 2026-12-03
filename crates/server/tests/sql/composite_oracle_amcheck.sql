create extension if not exists amcheck;
select bt_index_check('cf_p', true);
select bt_index_check('cf_n', true);
select bt_index_parent_check('cf_p', true, true);
select bt_index_parent_check('cf_n', true, true);
