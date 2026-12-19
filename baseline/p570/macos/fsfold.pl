#!/usr/bin/perl
# fsfold.pl FOLDED XACTS : cycles/xact inclusive under ROOT. Env TOP, SELF, DRILL, ROOT
use strict;
my ($f, $xacts) = @ARGV; my $root = $ENV{ROOT} // 'Session.*::simple_query$';
open my $fh, '<', $f or die; my (%inc, %self, %drill, $tot, $all);
while (<$fh>) { chomp; my ($s, $n) = /^(.*) (\d+)$/ or next; my @fr = split /\t/, $s; $all += $n;
  my $ri = -1; for my $k (0..$#fr) { if ($fr[$k] =~ /$root/) { $ri = $k; last } } next if $ri < 0;
  $tot += $n; my %seen; for my $k ($ri..$#fr) { $inc{$fr[$k]} += $n unless $seen{$fr[$k]}++ }
  $self{$fr[-1]} += $n;
  if ($ENV{DRILL}) { for my $k ($ri..$#fr) { if ($fr[$k] =~ /$ENV{DRILL}/) { $drill{$k < $#fr ? $fr[$k + 1] : '(self)'} += $n; last } } }
}
my $u = 1 / $xacts / 1000;
printf "session cycles %.1fk/xact; root %s: %.1fk cycles/xact\n", $all * $u, $root, $tot * $u;
my $top = $ENV{TOP} // 40;
my $pr = sub { my ($h, $lim) = @_; my $c = 0; for (sort { $h->{$b} <=> $h->{$a} } keys %$h) { last if $c++ >= $lim; printf "%8.2fk %5.1f%% %s\n", $h->{$_} * $u, 100 * $h->{$_} / $tot, substr($_, 0, 160) } };
$pr->(\%inc, $top);
if ($ENV{SELF}) { print "-- self\n"; $pr->(\%self, $ENV{SELF}) }
if ($ENV{DRILL}) { print "-- children of $ENV{DRILL}\n"; $pr->(\%drill, 30) }
