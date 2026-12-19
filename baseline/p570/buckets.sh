#!/bin/sh
# us per transaction by bucket from a perf.data (cpu-clock -F 499) and its pgbench output.
# Usage (container): buckets.sh ours|stock DATA WORKLOAD SECS
set -eu
who=$1; data=$2; wl=$3; secs=$4
tps=$(sed -n 's/^tps = \([0-9.]*\).*/\1/p' "$wl")
perf script -i "$data" -F comm,ip,sym 2>/dev/null | perl -e '
my ($who, $tps, $secs) = @ARGV;
my @b = $who eq "ours" ? (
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
) : (
  [parse => qr/^raw_parser/],
  [analyze => qr/^parse_analyze|^transformTopLevelStmt/],
  [rewrite => qr/^QueryRewrite/],
  [plan => qr/^pg_plan_queries/],
  [exec_init => qr/^standard_ExecutorStart|^ExecutorStart/],
  [exec_end => qr/^standard_ExecutorEnd|^ExecutorEnd|^PortalDrop/],
  [read_block => qr/^smgrstartreadv|^mdstartreadv|^FileStartReadV/],
  [evict => qr/^GetVictimBuffer/],
  [commit => qr/^CommitTransactionCommand|^finish_xact_command/],
  [wal_flush => qr/^XLogFlush/],
  [start_xact => qr/^StartTransactionCommand|^start_xact_command/],
  [send => qr/^socket_flush|^internal_flush/],
  [recv => qr/^pq_getbyte|^pq_recvbuf|^secure_read|^ReadCommand|^SocketBackend/],
  [exec => qr/^PortalRun\b|^standard_ExecutorRun/],
  [simple_query_other => qr/^exec_simple_query/],
);
my (%n, %k, %ch, %lf, $tot, @fr, $comm);
sub flush { return unless @fr; $tot++;
  my $bk = "other($comm)"; my $kern = $fr[0][1]; my $at = $#fr;
  my @r = reverse @fr;
  for my $i (0..$#r) { for my $x (@b) { if ($r[$i][0] =~ $x->[1]) { $bk = $x->[0]; $at = $i; } } }
  my $child = $at < $#r ? $r[$at + 1][0] : "(self)"; $child =~ s/::h[0-9a-f]{16}$//; $child = substr($child, 0, 110);
  $ch{$bk}{$child}++;
  if ($ENV{LEAF}) { my $l = ""; for my $f (@fr) { next if $f->[1]; ($l = $f->[0]) =~ s/::h[0-9a-f]{16}$//; last; } $lf{$bk}{substr($l, 0, 110)}++; }
  $n{$bk}++; $k{$bk}++ if $kern; @fr = (); }
while (<STDIN>) {
  if (/^\s+([0-9a-f]+)\s+(.*?)\s*$/) { my ($ip, $s) = ($1, $2); $s =~ s/\s*\(\S+\)$//; $s =~ s/\+0x[0-9a-f]+$//;
    push @fr, [$s, (length($ip) == 16 && $ip =~ /^ffff/) ? 1 : 0]; next; }
  flush();
  if (/\S/) { ($comm = $_) =~ s/^\s+|\s+$//g; }
}
flush();
my $xacts = $tps * $secs; my $us = 1e6 / 499 / $xacts;
printf "%s: tps %.0f, samples %d, CPU %.1f us/xact\n", $who, $tps, $tot, $tot * $us;
printf "%-22s %8s %8s %6s\n", "bucket", "us/xact", "kernel", "%";
printf "%-22s %8.1f %8.1f %6.1f\n", $_, $n{$_} * $us, ($k{$_}//0) * $us, 100 * $n{$_} / $tot for sort { $n{$b} <=> $n{$a} } keys %n;
for my $bk (split / /, ($ENV{DRILL} // "")) { print "-- $bk ", ($ENV{LEAF} ? "user leaves" : "children"), "\n"; my $h = ($ENV{LEAF} ? $lf{$bk} : $ch{$bk}) // {};
  printf "   %6.1f %s\n", $h->{$_} * $us, $_ for (grep { defined } (sort { $h->{$b} <=> $h->{$a} } keys %$h)[0..19]); }
' "$who" "$tps" "$secs"
