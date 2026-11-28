#!/usr/bin/env bash
#
# Downloads the offline basemap into ./tiles.
#
#   ./deploy/fetch-tiles.sh                 # NJ to southern Quebec, zoom 0-14
#   MAXZOOM=12 ./deploy/fetch-tiles.sh      # less detail, much smaller
#   BBOX=-73.75,40.90,-66.80,47.50 ./deploy/fetch-tiles.sh   # New England only (~550 MB at z14)
#   OUT=/var/lib/meshcore-mapper/tiles ./deploy/fetch-tiles.sh
#
# Copied from taco-analyzer deploy/fetch-tiles.sh. Changes: default bbox widened from
# New England to the area the mesh reaches, output file named basemap.pmtiles.
#
# The basemap is deliberately self-hosted: the map should not depend on a third-party
# tile server staying up or staying free. Nothing here is committed to git.
set -euo pipefail

PMTILES_VERSION="${PMTILES_VERSION:-1.31.2}"
# New Jersey and eastern Pennsylvania/New York through New England to southern
# Quebec and New Brunswick. Order is min_lon,min_lat,max_lon,max_lat.
BBOX="${BBOX:--76.00,38.80,-66.50,47.50}"
MAXZOOM="${MAXZOOM:-14}"
OUT="${OUT:-tiles}"
BUILD_DATE="${BUILD_DATE:-}"

say() { printf '\033[1;33m==>\033[0m %s\n' "$*"; }
die() { printf '\033[1;31m!!\033[0m %s\n' "$*" >&2; exit 1; }

command -v curl >/dev/null 2>&1 || die "curl is required."
command -v tar  >/dev/null 2>&1 || die "tar is required."

mkdir -p "$OUT"
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

# ------------------------------------------------------------ pmtiles CLI

case "$(uname -s)" in
	Linux*)             OS=Linux ;;
	Darwin*)            OS=Darwin ;;
	MINGW*|MSYS*|CYGWIN*) OS=Windows ;;
	*) die "Unsupported OS: $(uname -s)" ;;
esac
case "$(uname -m)" in
	x86_64|amd64) ARCH=x86_64 ;;
	arm64|aarch64) ARCH=arm64 ;;
	*) die "Unsupported architecture: $(uname -m)" ;;
esac

if [ "$OS" = "Windows" ]; then
	ASSET="go-pmtiles_${PMTILES_VERSION}_Windows_${ARCH}.zip"
	BIN="$TMP/pmtiles.exe"
else
	ASSET="go-pmtiles_${PMTILES_VERSION}_${OS}_${ARCH}.tar.gz"
	BIN="$TMP/pmtiles"
fi

say "Downloading pmtiles $PMTILES_VERSION ($OS/$ARCH)"
curl -fsSL -o "$TMP/$ASSET" \
	"https://github.com/protomaps/go-pmtiles/releases/download/v${PMTILES_VERSION}/${ASSET}"

if [ "$OS" = "Windows" ]; then
	command -v unzip >/dev/null 2>&1 || die "unzip is required on Windows."
	unzip -o -q "$TMP/$ASSET" -d "$TMP"
else
	tar xzf "$TMP/$ASSET" -C "$TMP"
fi
chmod +x "$BIN"

# ------------------------------------------------------------ basemap

# Protomaps publishes a daily planet build. Walk back from today until one
# resolves, since the current day's build may not have landed yet.
if [ -z "$BUILD_DATE" ]; then
	say "Finding the latest planet build"
	for i in $(seq 0 10); do
		if date -d "-${i} day" +%Y%m%d >/dev/null 2>&1; then
			d="$(date -d "-${i} day" +%Y%m%d)"          # GNU date
		else
			d="$(date -v-${i}d +%Y%m%d)"                 # BSD/macOS date
		fi
		if curl -fsI --max-time 20 "https://build.protomaps.com/${d}.pmtiles" >/dev/null 2>&1; then
			BUILD_DATE="$d"; break
		fi
	done
	[ -n "$BUILD_DATE" ] || die "No Protomaps build found in the last 10 days."
fi

say "Extracting bbox $BBOX at zoom 0-$MAXZOOM from build $BUILD_DATE"
say "Only the tiles in the box are downloaded, not the whole planet."
"$BIN" extract "https://build.protomaps.com/${BUILD_DATE}.pmtiles" \
	"$OUT/basemap.pmtiles" \
	--bbox="$BBOX" --maxzoom="$MAXZOOM" --download-threads=8

# ------------------------------------------------- glyphs and sprites

# MapLibre fetches these from a remote host by default. Self-hosting them is
# what makes the map render labels and icons with no internet connection.
say "Downloading fonts and sprites"
curl -fsSL -o "$TMP/assets.tar.gz" \
	"https://github.com/protomaps/basemaps-assets/archive/refs/heads/main.tar.gz"
mkdir -p "$TMP/assets"
tar xzf "$TMP/assets.tar.gz" -C "$TMP/assets"
ASSETS="$TMP/assets/basemaps-assets-main"

mkdir -p "$OUT/fonts" "$OUT/sprites"
# Latin faces only. The Devanagari stack is 6.8 MB and unused here.
for face in "Noto Sans Regular" "Noto Sans Medium" "Noto Sans Italic"; do
	rm -rf "$OUT/fonts/$face"
	cp -r "$ASSETS/fonts/$face" "$OUT/fonts/"
done
for theme in light dark; do
	cp "$ASSETS/sprites/v4/$theme.json" "$ASSETS/sprites/v4/$theme.png" "$OUT/sprites/"
	cp "$ASSETS/sprites/v4/$theme@2x.json" "$ASSETS/sprites/v4/$theme@2x.png" "$OUT/sprites/"
done

say "Done. $(du -sh "$OUT" | cut -f1) in $OUT/"
echo
echo "  Basemap:  $OUT/basemap.pmtiles  (build $BUILD_DATE, zoom 0-$MAXZOOM)"
echo "  Fonts:    $OUT/fonts/"
echo "  Sprites:  $OUT/sprites/"
echo
echo "  Served by meshcore-mapper at /tiles/ (MESHCORE_MAPPER_TILES_DIR)."
