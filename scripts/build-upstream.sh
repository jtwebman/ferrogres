#!/bin/sh
# Build and install stock Postgres from upstream/ into build/pg-install.
# Used as the reference server, for initdb, psql, pg_regress, isolationtester.
set -eu
root=$(cd "$(dirname "$0")/.." && pwd)
# build/ lives in the main checkout, shared by all worktrees.
build=$(cd "$(git -C "$root" rev-parse --git-common-dir)/.." && pwd)/build
export PATH="/opt/homebrew/opt/bison/bin:$PATH"
export PERL5LIB="$HOME/perl5/lib/perl5${PERL5LIB:+:$PERL5LIB}"
export PKG_CONFIG_PATH="/opt/homebrew/opt/icu4c@79/lib/pkgconfig:/opt/homebrew/opt/openssl@3/lib/pkgconfig:/opt/homebrew/opt/readline/lib/pkgconfig:/opt/homebrew/opt/lz4/lib/pkgconfig:/opt/homebrew/opt/zstd/lib/pkgconfig${PKG_CONFIG_PATH:+:$PKG_CONFIG_PATH}"
if [ ! -d "$build/pg" ]; then
  meson setup "$build/pg" "$root/upstream" \
    --prefix="$build/pg-install" --buildtype=release \
    -Dtap_tests=enabled -Dcassert=false -Dssl=openssl -Dicu=enabled \
    -Dlz4=enabled -Dzstd=enabled -Dreadline=enabled
fi
ninja -C "$build/pg"
ninja -C "$build/pg" install
