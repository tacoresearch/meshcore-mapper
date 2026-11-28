"""Add jobs, outbox, telemetry, contacts to a database so every API view has data."""
import json, sys, time
sys.path.insert(0, "src")
from meshcore_mapper.store import Store
from meshcore_mapper import protocol as P
s = Store(sys.argv[1])
db = s.db
now = time.time()
keys = [r[0] for r in db.execute("SELECT pubkey FROM nodes ORDER BY pubkey")]
rpt = db.execute("SELECT pubkey FROM nodes WHERE node_type='repeater' ORDER BY pubkey").fetchall()
chat = db.execute("SELECT pubkey FROM nodes WHERE node_type='chat' ORDER BY pubkey").fetchall()
s.set_meta("self_pubkey", "ab" * 32)
def job(kind, target, status, args=None, result=None, client="1.2.3.4", error=None, created=None):
    db.execute("INSERT INTO radio_jobs(kind, status, created_at, started_at, done_at, result, error, client, target, args)"
               " VALUES (?,?,?,?,?,?,?,?,?,?)", (kind, status, created or now - 7200, now - 7199, now - 7190,
               json.dumps(result) if result else None, error, client, target, json.dumps(args) if args else None))
t0 = rpt[0][0]
job("trace", t0, "done", {"path": [t0[:2], t0[:2]], "route": t0[:2], "tag": 5},
    {"path": [t0[:2], t0[:2]], "snrs": [6.25, -3.5], "final_snr": 7.75})
job("discover", chat[0][0], "done", None, {"out_path": rpt[1][0][:2] + "," + rpt[2][0][:2], "in_path": "", "late_s": 40.0})
job("discover", chat[1][0], "failed", error="no answer from the node (it may be out of range or offline)")
job("telemetry_remote", chat[0][0], "done", None,
    {"readings": [{"channel": 1, "metric": "voltage", "unit": "V", "value": 4.1}, {"channel": 2, "metric": "humidity", "unit": "%", "value": 46.5}]},
    client="scheduled")
job("advert", None, "done", {"flood": True})
job("telemetry", None, "done")
job("import_contacts", None, "done", None, {"expected": 2, "contacts": 2, "new": 1, "updated": 1, "unchanged": 0, "with_location": 1, "errors": 0})
db.execute("INSERT INTO telemetry_watch(node, added_at, client, interval_s, last_request_at) VALUES (?,?,?,?,?)",
           (chat[0][0], now - 7000, "1.2.3.4", 3600, now - 3000))
for i in range(60):
    at = now - 60000 + i * 1000.0
    rows = [(1, "voltage", "V", 4.0 + i / 100), (1, "temperature", "°C", 17.7 - i / 10), (0, "storage_used", "%", 74.0)]
    s.record_telemetry(("ab" * 6), rows, at)
    if i % 3 == 0:
        s.record_telemetry(chat[0][0][:12], [(1, "voltage", "V", 3.7 + i / 1000)], at)
dm_prefix = db.execute("SELECT sender_prefix FROM messages WHERE kind='dm' LIMIT 1").fetchone()[0]
for i, (kind, ch, dest, text, status) in enumerate([
        ("channel", 0, None, "hello from the page", "sent"), ("dm", None, dm_prefix, "hi back 👋", "delivered"),
        ("dm", None, "aabbccddeeff", "to a stranger", "failed"), ("dm", None, dm_prefix, "pending one", "sent")]):
    db.execute("INSERT INTO outbox(created_at, kind, channel_idx, dest, text, status, attempts, route, rtt_ms, error)"
               " VALUES (?,?,?,?,?,?,?,?,?,?)", (now - 5000 + i * 100, kind, ch, dest, text, status, 1,
               "flood" if kind == "dm" else None, 742 if status == "delivered" else None,
               "recipient is not in the radio's contact list" if status == "failed" else None))
# a contact-only node
f = bytes([P.RESP_CONTACT]) + b"\x55" * 32 + bytes([1, 0, 0x42]) + bytes.fromhex(rpt[0][0][:4] + rpt[1][0][:4]).ljust(64, b"\0") \
    + "DEMO contact only".encode().ljust(32, b"\0") + (1764150000).to_bytes(4, "little") + bytes(8) + bytes(4)
s.import_contact(P.parse_contact(f), now)
db.commit()
print("enriched", sys.argv[1])
