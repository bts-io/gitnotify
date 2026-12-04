#!/usr/bin/env bash
set -euo pipefail

root=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd)
scratch=$(mktemp -d)
trap 'rm -rf -- "$scratch"' EXIT
db="$scratch/schema.sqlite"
for migration in "$root"/cloud/migrations/*.sql; do
  sqlite3 -batch -bail "$db" < "$migration"
done
sqlite3 -batch -bail -noheader "$db" < "$root/selfhosted/tests/schema-query.sql"
