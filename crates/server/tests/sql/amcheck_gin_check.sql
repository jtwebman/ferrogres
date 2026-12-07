-- gin_index_check on the indexes of amcheck_gin.sql.
select gin_index_check('ag_leaf');
select gin_index_check('ag_inner');
select gin_index_check('ag_cols');
select gin_index_check('ag_pkey');
select gin_index_check('ag_ckey');
select gin_index_check('ag_post');
select gin_index_check('ag_zero');
select gin_index_check('ag_size');
select gin_index_check('ag_tid');
select gin_index_check('ag_pdl');
select gin_index_check('ag_del');
