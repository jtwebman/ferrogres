#!/bin/sh
# us/xact under frames matching each regex, split by the next 1-2 frames below it.
# Usage (container): sub.sh DATA WORKLOAD SECS 'regex1' 'regex2' ...
set -eu
data=$1; wl=$2; secs=$3; shift 3
tps=$(sed -n 's/^tps = \([0-9.]*\).*/\1/p' "$wl")
perf script -i "$data" -F comm,ip,sym 2>/dev/null | perl -e '
my ($tps, $secs, @re) = @ARGV; my $us = 1e6 / 499 / ($tps * $secs);
my (%t, %c, @fr);
sub nm { my $s = shift; $s =~ s/::h[0-9a-f]{16}$//; $s =~ s/\s*\(\S+\)$//; $s =~ s/\+0x[0-9a-f]+$//; substr($s, 0, 120) }
sub flush { return unless @fr; my @r = reverse @fr;
  for my $re (@re) { for my $i (0..$#r) { if ($r[$i] =~ /$re/) {
      # skip junk inline frames (Try::branch, drop_glue wrappers stay)
      my @k = grep { !/as core::ops::try_trait::Try>::branch|^\[unknown\]$/ } @r[$i+1..$#r];
      $t{$re}++; $c{$re}{(@k ? nm($k[0]) : "(self)") . (@k > 1 ? "  <  " . nm($k[1]) : "")}++; last; } } }
  @fr = (); }
while (<STDIN>) { if (/^\s+([0-9a-f]+)\s+(.*?)\s*$/) { push @fr, $2; next; } flush(); }
flush();
for my $re (@re) { printf "== %s: %.1f us/xact\n", $re, ($t{$re}//0) * $us; my $h = $c{$re} // {};
  printf "   %5.2f %s\n", $h->{$_} * $us, $_ for (grep { defined } (sort { $h->{$b} <=> $h->{$a} } keys %$h)[0..($ENV{N}//25)]); }
' "$tps" "$secs" "$@"
