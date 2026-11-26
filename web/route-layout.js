// Places every stop of a route on the map, including stops with no known location.
//
// A route is: origin node -> hop 1 -> ... -> hop n -> home (the listening node).
// Stops without a location ("black boxes") get a stand-in position so the route can still be
// drawn in order:
//   * between two known stops: spaced evenly on the straight line between them
//   * before the first known stop (only possible when the origin itself has no location):
//     continued outward, away from home, along the line through the first known stops
// Stand-in positions are flagged `placed: true`; they are schematic, not real locations.
//
// Pure function, no map or DOM dependencies.

const KM_PER_DEG_LAT = 111.32;
const MIN_STEP_KM = 3;
const MAX_STEP_KM = 25;

function kmBetween(a, b) {
  const kx = KM_PER_DEG_LAT * Math.cos(((a.lat + b.lat) / 2) * (Math.PI / 180));
  return Math.hypot((b.lon - a.lon) * kx, (b.lat - a.lat) * KM_PER_DEG_LAT);
}

/**
 * @param {Array<{lat:number|null, lon:number|null}>} stops  origin first, home last
 * @returns same objects, copied, each with lat/lon filled and `placed` true where invented
 */
export function layoutRoute(stops) {
  const out = stops.map((s) => ({ ...s, placed: s.lat == null || s.lon == null }));
  const known = out.map((s, i) => (s.placed ? -1 : i)).filter((i) => i >= 0);
  if (known.length === 0) return out; // nothing to anchor on; caller shows the list only

  // Runs between two known stops: even spacing on the straight line.
  for (let k = 0; k + 1 < known.length; k++) {
    const i = known[k];
    const j = known[k + 1];
    for (let m = i + 1; m < j; m++) {
      const t = (m - i) / (j - i);
      out[m].lat = out[i].lat + (out[j].lat - out[i].lat) * t;
      out[m].lon = out[i].lon + (out[j].lon - out[i].lon) * t;
    }
  }

  // Leading run (origin has no location): continue outward from the first known stop.
  const first = known[0];
  if (first > 0) {
    const a = out[first];
    let dLat, dLon, stepKm;
    if (known.length > 1) {
      const b = out[known[1]]; // the next known stop, nearer home
      const span = kmBetween(a, b);
      stepKm = Math.min(MAX_STEP_KM, Math.max(MIN_STEP_KM, span / (known[1] - first)));
      dLat = a.lat - b.lat;
      dLon = a.lon - b.lon;
      if (span < 1e-6) { dLat = 1; dLon = 0; } // two known stops on top of each other: go north
    } else {
      // Only home is known: draw the chain due north of it.
      stepKm = 8;
      dLat = 1;
      dLon = 0;
    }
    // Unit vector in km space, then convert one step to degrees.
    const kx = KM_PER_DEG_LAT * Math.cos(a.lat * (Math.PI / 180));
    const len = Math.hypot(dLon * kx, dLat * KM_PER_DEG_LAT) || 1;
    const stepLat = ((dLat * KM_PER_DEG_LAT) / len) * (stepKm / KM_PER_DEG_LAT);
    const stepLon = ((dLon * kx) / len) * (stepKm / kx);
    for (let m = first - 1, n = 1; m >= 0; m--, n++) {
      out[m].lat = a.lat + stepLat * n;
      out[m].lon = a.lon + stepLon * n;
    }
  }
  return out;
}
