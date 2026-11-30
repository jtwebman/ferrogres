#!/bin/sh
# Start/stop a stock Postgres 20 reference server.
# Usage: scripts/stock-server.sh start|stop|restart [port]   (default port 54320)
# Data: build/stock-<port>, socket dir: build/sock (Unix socket only plus localhost TCP).
set -eu
root=$(cd "$(dirname "$0")/.." && pwd)
# build/ lives in the main checkout, shared by all worktrees.
build=$(cd "$(git -C "$root" rev-parse --git-common-dir)/.." && pwd)/build
bin="$build/pg-install/bin"
port=${2:-54320}
data="$build/stock-$port"
mkdir -p "$build/sock"
case "${1:-}" in
  start)
    [ -d "$data" ] || "$bin/initdb" -D "$data" -U postgres --no-instructions -E UTF8 --locale=C >/dev/null
    "$bin/pg_ctl" -D "$data" -l "$data.log" -w -o "-p $port -k $build/sock -c listen_addresses=localhost" start >/dev/null
    echo "stock server on port $port (host $build/sock)" ;;
  stop) "$bin/pg_ctl" -D "$data" -m fast -w stop >/dev/null ;;
  restart) "$0" stop "$port"; "$0" start "$port" ;;
  *) echo "usage: $0 start|stop|restart [port]" >&2; exit 2 ;;
esac
