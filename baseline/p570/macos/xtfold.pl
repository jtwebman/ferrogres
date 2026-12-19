#!/usr/bin/perl
# xtfold.pl < cpu-profile.xml > folded (root;...;leaf weight), session threads only
use strict;
my (%name, %bt, %w, %thr); local $/; my $x = <STDIN>;
my $n = 0; my %out;
while ($x =~ m{<row>(.*?)</row>}gs) { my $r = $1;
  my $t; if ($r =~ m{<thread id="(\d+)" fmt="([^"]*)"}) { $thr{$1} = $2; $t = $2 } elsif ($r =~ m{<thread ref="(\d+)"}) { $t = $thr{$1} }
  next unless $t =~ /^session/;
  my $wt; if ($r =~ m{<cycle-weight id="(\d+)"[^>]*>(\d+)<}) { $w{$1} = $2; $wt = $2 } elsif ($r =~ m{<cycle-weight ref="(\d+)"}) { $wt = $w{$1} }
  my @f;
  if ($r =~ m{<tagged-backtrace id="(\d+)"[^>]*>(.*?)</tagged-backtrace>}s) { my ($id, $b) = ($1, $2);
    while ($b =~ m{<frame (id|ref)="(\d+)"(?: name="([^"]*)")?}g) { if ($1 eq 'id') { $name{$2} = $3 // '?' } push @f, $name{$2} } s/&lt;/</g, s/&gt;/>/g, s/&quot;/"/g, s/&amp;/&/g for @f;
    $bt{$id} = [@f] }
  elsif ($r =~ m{<tagged-backtrace ref="(\d+)"}) { @f = @{$bt{$1}} }
  $out{join("\t", reverse @f)} += $ENV{COUNT} ? 1 : $wt;
}
print "$_ $out{$_}\n" for keys %out;
