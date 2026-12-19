#!/usr/bin/perl
# bkfold.pl FOLDED XACTS : buckets.sh's "ours" buckets from folded stacks (samples/xact*1000); DRILL="b1 b2" children, LEAF=1 leaves
use strict;
my ($f, $xacts) = @ARGV;
my @b = (
  [parse => qr/raw_parser|Session>::parse\b/],
  [analyze => qr/query::analyze::|query::lockcmds::lock_query/],
  [rewrite => qr/query::rewrite::/],
  [plan => qr/query::plan::plan_with|query::plan::plan_query|query::plan::preprocess_query|query::plan::flatten_perms/],
  [exec_init => qr/query::exec::init\b|modify::start_rows|IndexScanNode>::new/],
  [read_block => qr/Smgr>::read_block/],
  [evict => qr/bufmgr::Shared>::evict/],
  [commit => qr/Session>::finish_xact_command/],
  [wal_flush => qr/xlog::flush_upto/],
  [start_xact => qr/Session>::start_xact_command/],
  [send => qr/Conn<.*>::flush|UnixStream as core::io::write::Write/],
  [recv => qr/ReadWaiter|UnixStream as alloc::io::read::Read|read_msg/],
  [exec => qr/query::execute_params_ex|query::run_datums/],
  [prepare_other => qr/query::prepare_full/],
  [simple_query_other => qr/Session>::simple_query/],
);
open my $fh, '<', $f or die; my (%n, %ch, $tot);
while (<$fh>) { chomp; my ($s, $c) = /^(.*) (\d+)$/ or next; my @fr = split /\t/, $s; $tot += $c;
  my $bk = 'other(session)'; my $at = $#fr;
  for my $i (0..$#fr) { for my $x (@b) { if ($fr[$i] =~ $x->[1]) { $bk = $x->[0]; $at = $i } } }
  my $child = $ENV{LEAF} ? $fr[-1] : ($at < $#fr ? $fr[$at + 1] : '(self)');
  $ch{$bk}{substr($child, 0, 130)} += $c; $n{$bk} += $c; }
my $u = 1000 / $xacts;
printf "%-22s %8.1f samples/kxact\n", 'total', $tot * $u;
printf "%-22s %8.1f %5.1f%%\n", $_, $n{$_} * $u, 100 * $n{$_} / $tot for sort { $n{$b} <=> $n{$a} } keys %n;
for my $bk (split / /, $ENV{DRILL} // '') { print "-- $bk\n"; my $h = $ch{$bk}; my $k = 0;
  for (sort { $h->{$b} <=> $h->{$a} } keys %$h) { last if $k++ >= ($ENV{N} // 20); printf "   %7.1f %s\n", $h->{$_} * $u, $_ } }
