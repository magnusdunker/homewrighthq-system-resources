"""Plays HomewrightHQ against the plugin binary: initialize, config flow,
setup, one poll, the snapshot service, options flow, unload and shutdown.

    python scripts/smoke.py path/to/plugin [interval]
"""
import json
import subprocess
import sys
import tempfile
import threading
import time

exe = sys.argv[1]
interval = int(sys.argv[2]) if len(sys.argv) > 2 else 5
data = tempfile.mkdtemp()
p = subprocess.Popen([exe], stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=sys.stderr, text=True, encoding="utf-8", bufsize=1)

replies = {}
states = {}
entities = {}
lock = threading.Condition()
next_id = [0]


def send(obj):
    p.stdin.write(json.dumps(obj) + "\n")
    p.stdin.flush()


def answer(msg):
    m, params = msg["method"], msg.get("params", {})
    if m == "device/register":
        res = dict(params["device"], id="dev1")
    elif m == "entity/add":
        e = params["entity"]
        eid = "sensor." + (e.get("suggested_object_id") or e["unique_id"])
        entities[eid] = e
        res = {"entity_id": eid}
    elif m == "state/set":
        states[params["entity_id"]] = (params["state"], params.get("attributes"))
        res = None
    elif m == "state/unavailable":
        states[params["entity_id"]] = ("unavailable", None)
        res = None
    else:
        res = None
    send({"jsonrpc": "2.0", "id": msg["id"], "result": res})


def reader():
    for line in p.stdout:
        msg = json.loads(line)
        if "method" in msg:
            answer(msg)
        else:
            with lock:
                replies[msg["id"]] = msg
                lock.notify_all()


threading.Thread(target=reader, daemon=True).start()


def call(method, params):
    next_id[0] += 1
    i = next_id[0]
    send({"jsonrpc": "2.0", "id": i, "method": method, "params": params})
    with lock:
        lock.wait_for(lambda: i in replies, timeout=30)
        r = replies.get(i) or sys.exit(f"{method}: no reply")
    if "error" in r:
        sys.exit(f"{method}: {r['error']}")
    return r["result"]


init = call("initialize", {"api_version": 1, "homewright_version": "test", "domain": "system_resources", "data_dir": data, "language": "da"})
assert init["api_version"] == 1 and init["options_flow"], init

flow = {"flow_id": "f1", "source": "user", "data": {}}
form = call("config_flow", {"flow": flow, "step": "user", "input": None})["result"]
assert form["type"] == "form", form
bad = call("config_flow", {"flow": flow, "step": "user", "input": {"scan_interval": 1}})["result"]
assert bad["errors"] == {"scan_interval": "interval"}, bad
done = call("config_flow", {"flow": flow, "step": "user", "input": {"scan_interval": interval, "per_core": True}})
assert done["result"]["type"] == "create_entry" and done["unique_id"] == "system_resources", done
entry = {"entry_id": "E1", "domain": "system_resources", "title": done["result"]["title"], "data": done["result"]["data"], "options": {}}

t = time.time()
assert call("setup_entry", {"entry": entry}) is None
print(f"setup took {time.time() - t:.2f} s, {len(entities)} entities")
first = dict(states)
time.sleep(interval + 1.5)
changed = [k for k in states if states[k] != first.get(k)]
assert changed, "the poller updated nothing"

for eid, (state, attrs) in sorted(states.items()):
    e = entities[eid]
    flags = " (disabled by default)" if e.get("disabled_by_default") else ""
    print(f"  {eid:45} {state:>28} {e.get('unit_of_measurement') or '':5} {e['name']}{flags}")

snap = call("service/call", {"entry_id": "E1", "service": "snapshot", "data": {}, "entity_ids": [], "return_response": True})
assert snap["memory"]["total_bytes"] > 0, snap
print("snapshot keys:", sorted(snap), "figures:", len(snap["figures"]))
assert call("diagnostics", {"entry": entry})["host"]

opt = call("options_flow", {"flow": {"flow_id": "f2", "source": "options", "entry": dict(entry, options={"scan_interval": 60})}, "step": "options", "input": None})
assert opt["result"]["schema"]["properties"]["scan_interval"]["default"] == 60, opt

assert call("unload_entry", {"entry_id": "E1"}) is None
send({"jsonrpc": "2.0", "method": "shutdown"})
p.wait(timeout=10)
print("OK, exit code", p.returncode)
