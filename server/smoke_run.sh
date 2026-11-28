#!/bin/bash
# `meshcore-mapper run` configured only by environment (as the systemd unit does).
set -u
BIN=${BIN:-$(dirname "$0")/target/release/meshcore-mapper}
D=$(mktemp -d)
mkdir -p $D/web $D/tiles
for _ in $(seq 50); do printf '<!doctype html><title>map</title>'; done > $D/web/index.html
head -c 4096 /dev/urandom > $D/tiles/basemap.pmtiles
for PORT in /dev/ttyNOPE ble:AA:BB:CC:DD:EE:FF; do
  echo "== port $PORT"
  MESHCORE_MAPPER_DB=$D/mesh.db MESHCORE_MAPPER_PORT=$PORT MESHCORE_MAPPER_LISTEN=127.0.0.1:8093 \
    MESHCORE_MAPPER_WEB_DIR=$D/web MESHCORE_MAPPER_TILES_DIR=$D/tiles $BIN run 2>$D/log & P=$!
  sleep 7
  echo "health: $(curl -s 127.0.0.1:8093/api/health)"
  curl -s -o /dev/null -D - -H 'Accept-Encoding: zstd, gzip' 127.0.0.1:8093/ | grep -iE '^(HTTP|content-encoding|cache-control|content-type)'
  curl -s -o /dev/null -D - -H 'Range: bytes=10-19' 127.0.0.1:8093/tiles/basemap.pmtiles | grep -iE '^(HTTP|content-range|cache-control|content-length)'
  curl -s -o /dev/null -w "missing file: %{http_code}\n" 127.0.0.1:8093/nope.js
  kill -TERM $P; wait $P; echo "exit code after SIGTERM: $?"
  cat $D/log
done
echo "== missing web and tiles dirs"
MESHCORE_MAPPER_DB=$D/mesh.db MESHCORE_MAPPER_PORT=/dev/ttyNOPE MESHCORE_MAPPER_LISTEN=127.0.0.1:8093 \
  MESHCORE_MAPPER_WEB_DIR=$D/none MESHCORE_MAPPER_TILES_DIR=$D/none2 $BIN run 2>/dev/null & P=$!
sleep 1.5
curl -s -o /dev/null -w "index: %{http_code} " 127.0.0.1:8093/; curl -s -o /dev/null -w "tiles: %{http_code} " 127.0.0.1:8093/tiles/x
echo "api: $(curl -s 127.0.0.1:8093/api/health)"
kill -TERM $P; wait $P; echo "exit $?"
echo "== listen only, SIGTERM"
MESHCORE_MAPPER_DB=$D/mesh.db $BIN listen --port /dev/ttyNOPE 2>&1 & P=$!
sleep 1; kill -TERM $P; wait $P; echo "exit $?"
echo "== port 80 without permission"
MESHCORE_MAPPER_DB=$D/mesh.db $BIN run --port /dev/ttyNOPE 2>&1 | tail -2; echo "exit ${PIPESTATUS[0]}"
rm -rf $D
