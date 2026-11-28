#!/bin/bash
# DB-format and API parity: Python reference (~/work/ref) vs Rust (~/work/server).
set -u
HERE=$(cd "$(dirname "$0")" && pwd)
cd "$HERE"
REF=${REF:-~/work/ref}            # Python reference checkout (read-only)
VENV=${VENV:-~/work/venv}        # python3 venv (stdlib only is enough)
PYMM="env PYTHONPATH=$REF/src $VENV/bin/python -m meshcore_mapper"
RSMM=${BIN:-$HERE/../target/release/meshcore-mapper}
rm -rf db && mkdir db
echo "== 1. fresh schema"
$PYMM --db db/fresh-py.db summary >/dev/null
$RSMM --db db/fresh-rs.db summary >/dev/null
diff <(sqlite3 db/fresh-py.db .schema) <(sqlite3 db/fresh-rs.db .schema) && echo "schema identical"
echo "== 2. same capture replayed by both"
(cd $REF && $VENV/bin/python $HERE/gen_capture.py $HERE/db/capture.jsonl $HERE/db/demo-py.db)
echo "py replay: $($PYMM --db db/py.db replay db/capture.jsonl 2>/dev/null)"
echo "rs replay: $($RSMM --db db/rs.db replay db/capture.jsonl 2>/dev/null)"
$PYMM --db db/py.db set-home 41.679614 -72.940745; $RSMM --db db/rs.db set-home 41.679614 -72.940745
dump() {
  for t in $(sqlite3 "$1" "SELECT name FROM sqlite_master WHERE type='table' ORDER BY name"); do
    echo "## $t"
    if [ "$t" = channels ]; then sqlite3 "$1" ".mode quote" "SELECT idx,name,hash FROM channels ORDER BY 1"
    else sqlite3 "$1" ".mode quote" "SELECT * FROM $t ORDER BY rowid"; fi
  done
}
if diff <(dump db/py.db) <(dump db/rs.db) > db/dump.diff; then echo "table contents identical ($(dump db/py.db | wc -l) lines)"
else echo "DUMP DIFF:"; head -40 db/dump.diff; fi
echo "== 3. CLI reports, each program on the other's database"
for args in "summary" "reach" "reach --by hops" "reach --type repeater -n 5" "paths DEMO" "paths zzz"; do
  a=$($PYMM --db db/rs.db $args 2>&1; echo "rc=$?"); b=$($RSMM --db db/py.db $args 2>&1; echo "rc=$?")
  c=$($PYMM --db db/py.db $args 2>&1; echo "rc=$?")
  if [ "$a" = "$b" ] && [ "$a" = "$c" ]; then echo "same: $args"; else echo "DIFF: $args"; diff <(echo "$c") <(echo "$b") | head -10; fi
done
for f in py rs; do
  a=$($PYMM --db db/$f.db backup db/b-py-$f.db.gz); b=$($RSMM --db db/$f.db backup db/b-rs-$f.db.gz)
  echo "backup py: $a"; echo "backup rs: $b"
  $PYMM verify db/b-rs-$f.db.gz && $RSMM verify db/b-py-$f.db.gz && gzip -t db/b-rs-$f.db.gz && echo "cross-verify ok ($f)"
done
echo "== 4. API"
cp db/py.db db/base.db
(cd $REF && $VENV/bin/python $HERE/enrich.py $HERE/db/base.db)
cp db/base.db db/api-py.db; cp db/base.db db/api-rs.db
$PYMM --db db/api-py.db web --port 8091 2>db/py-web.log & P1=$!
$RSMM --db db/api-rs.db web --port 8092 2>db/rs-web.log & P2=$!
sleep 1.5
$VENV/bin/python compare_api.py
kill $P1 $P2; wait 2>/dev/null
echo "== 5. Python reads the Rust-written API database, Rust the Python one"
$PYMM --db db/api-rs.db summary | head -3; $RSMM --db db/api-py.db summary | head -3
diff <(sqlite3 db/api-py.db .schema) <(sqlite3 db/api-rs.db .schema) && echo "schemas still identical after both servers ran"
echo "== 6. demo-db (tools/demo_db.py) with the same fixed clock"
a=$(cd $REF && $VENV/bin/python -c "import sys, time, runpy; time.time = lambda: 1800000000.0; sys.argv = ['demo_db.py', '$HERE/db/demo-py.db']; runpy.run_path('tools/demo_db.py', run_name='__main__')")
b=$(MESHCORE_MAPPER_DEMO_NOW=1800000000 $RSMM demo-db $HERE/db/demo-rs.db)
echo "py: $a"; echo "rs: $b"
if diff <(dump db/demo-py.db) <(dump db/demo-rs.db) > db/demo.diff; then echo "demo-db table contents identical ($(dump db/demo-py.db | wc -l) lines)"
else echo "DEMO DUMP DIFF:"; head -20 db/demo.diff; fi
