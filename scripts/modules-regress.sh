#!/bin/sh
# Run the plain-SQL src/test/modules pg_regress tests against ferrogres: the same machinery as
# scripts/contrib-regress.sh (see its header; same flags/env, baseline in tests/modules-passcount.txt
# and tests/modules-passlist.txt). Modules that only test C internals (DEVIATIONS.md) are skipped;
# commit_ts runs with its commit_ts.conf, unsafe_tests on a server of their own.
# Usage: scripts/modules-regress.sh [--check|--save|--stock] [port]   (env: FERRO_CONTRIB_ONLY=regex)
# Keep SUITE_SKIP in step with DEVIATIONS.md ("src/test/modules skipped").
export SUITE=modules SUITE_PATH=/upstream/src/test/modules/
export SUITE_TEMPCONF="commit_ts unsafe_tests"
export SUITE_SKIP="dummy_index_am dummy_seclabel plsample spgist_name_ops test_binaryheap test_bitmapset \
test_bloomfilter test_copy_callbacks test_cplusplusext test_custom_types test_ddl_deparse test_dsa \
test_dsm_registry test_ginpostinglist test_integerset test_lfind test_lwlock_tranches test_oat_hooks \
test_parser test_predtest test_radixtree test_rbtree test_regex test_resowner test_rls_hooks \
test_saslprep test_shm_mq test_slru test_tidstore"
exec "$(dirname "$0")/contrib-regress.sh" "$@"
