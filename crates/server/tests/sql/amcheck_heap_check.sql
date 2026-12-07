-- verify_heapam's options on the table of amcheck_heap.sql.
select * from verify_heapam('ah_t', check_toast := true);
select * from verify_heapam('ah_t', on_error_stop := true);
select * from verify_heapam('ah_t');
select * from verify_heapam('ah_t', skip := 'all-frozen', check_toast := true);
select * from verify_heapam('ah_t', skip := 'all-visible', startblock := 0, endblock := 0);
select v.* from pg_class c, verify_heapam(c.reltoastrelid, check_toast := true) v
  where c.relname = 'ah_t';
