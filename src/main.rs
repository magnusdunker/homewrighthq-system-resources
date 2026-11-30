//! HomewrightHQ custom integration `system_resources`: sensors for CPU,
//! memory, disks, network, temperature and uptime of the machine
//! HomewrightHQ runs on, and the service `system_resources.snapshot` that
//! returns everything at once.
//!
//! It speaks the plugin protocol (JSON-RPC 2.0, one object per line on
//! stdin and stdout) described in HomewrightHQ's `docs/custom-integrations.md`.

mod metrics;

use std::collections::HashMap;
use std::io::{BufRead, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use serde_json::{json, Value};

use crate::metrics::{Collector, Metric};

const DOMAIN: &str = "system_resources";
const DEFAULT_INTERVAL: u64 = 30;
const MIN_INTERVAL: u64 = 5;
const MAX_INTERVAL: u64 = 3600;

type Waiting = Arc<Mutex<HashMap<u64, mpsc::Sender<Value>>>>;

/// What `initialize` told us.
struct Init {
    data_dir: PathBuf,
    language: String,
}

static INIT: OnceLock<Init> = OnceLock::new();

fn language() -> &'static str {
    INIT.get().map(|i| i.language.as_str()).unwrap_or("en")
}

fn data_dir() -> PathBuf {
    INIT.get()
        .map(|i| i.data_dir.clone())
        .or_else(|| std::env::var_os("HOMEWRIGHT_DATA_DIR").map(PathBuf::from))
        .unwrap_or_else(|| PathBuf::from("."))
}

/// The writing half of the connection, and the calls waiting for a reply.
struct Out {
    waiting: Waiting,
    next: AtomicU64,
}

impl Out {
    fn send(&self, v: Value) {
        let mut o = std::io::stdout().lock();
        let _ = writeln!(o, "{v}");
        let _ = o.flush();
    }

    /// Call HomewrightHQ and wait for the result.
    fn call(&self, method: &str, params: Value) -> Result<Value, Value> {
        let id = self.next.fetch_add(1, Ordering::Relaxed) + 1;
        let (tx, rx) = mpsc::channel();
        self.waiting.lock().unwrap().insert(id, tx);
        self.send(json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }));
        let reply = rx.recv_timeout(Duration::from_secs(60)).map_err(|_| {
            self.waiting.lock().unwrap().remove(&id);
            json!({ "message": format!("{method}: no answer") })
        })?;
        match reply.get("error") {
            Some(e) => Err(e.clone()),
            None => Ok(reply["result"].clone()),
        }
    }
}

/// A set-up entry: its collector and the poller's stop signal.
struct Running {
    collector: Arc<Mutex<Collector>>,
    stop: mpsc::Sender<()>,
}

static ENTRIES: Mutex<Option<HashMap<String, Running>>> = Mutex::new(None);

fn err(kind: &str, msg: impl Into<String>) -> Value {
    json!({ "code": -32000, "message": msg.into(), "data": { "kind": kind } })
}

/// The interval and per-core choice of an entry: options over data.
fn settings(entry: &Value) -> (u64, bool) {
    let get = |k: &str| entry["options"].get(k).filter(|v| !v.is_null()).or_else(|| entry["data"].get(k)).cloned();
    let interval = get("scan_interval").and_then(|v| v.as_u64()).unwrap_or(DEFAULT_INTERVAL).clamp(MIN_INTERVAL, MAX_INTERVAL);
    let per_core = get("per_core").and_then(|v| v.as_bool()).unwrap_or(false);
    (interval, per_core)
}

fn form(step_id: &str, interval: u64, per_core: bool, errors: Value) -> Value {
    json!({ "result": {
        "type": "form",
        "step_id": step_id,
        "schema": {
            "type": "object",
            "required": ["scan_interval"],
            "properties": {
                "scan_interval": { "type": "integer", "title": "Opdateringsinterval (sekunder)", "minimum": MIN_INTERVAL, "maximum": MAX_INTERVAL, "default": interval },
                "per_core": { "type": "boolean", "title": "En sensor pr. CPU-kerne", "default": per_core },
            },
        },
        "errors": errors,
        "description_placeholders": { "host": metrics::host() },
    } })
}

/// Validates a form's input; `Err` is the form again with the error.
fn read_input(step_id: &str, input: &Value) -> Result<Value, Value> {
    let interval = input["scan_interval"].as_u64().or_else(|| input["scan_interval"].as_f64().map(|f| f as u64));
    let per_core = input["per_core"].as_bool().unwrap_or(false);
    match interval {
        Some(i) if (MIN_INTERVAL..=MAX_INTERVAL).contains(&i) => Ok(json!({ "scan_interval": i, "per_core": per_core })),
        _ => Err(form(step_id, DEFAULT_INTERVAL, per_core, json!({ "scan_interval": "interval" }))),
    }
}

fn config_flow(p: &Value) -> Result<Value, Value> {
    let input = &p["input"];
    if input.is_null() {
        return Ok(form("user", DEFAULT_INTERVAL, false, json!({})));
    }
    match read_input("user", input) {
        Ok(data) => Ok(json!({ "result": { "type": "create_entry", "title": metrics::host(), "data": data }, "unique_id": DOMAIN })),
        Err(form) => Ok(form),
    }
}

fn options_flow(p: &Value) -> Result<Value, Value> {
    let input = &p["input"];
    if input.is_null() {
        let (interval, per_core) = settings(&p["flow"]["entry"]);
        return Ok(form("options", interval, per_core, json!({})));
    }
    match read_input("options", input) {
        Ok(data) => Ok(json!({ "result": { "type": "create_entry", "title": "", "data": data } })),
        Err(form) => Ok(form),
    }
}

fn entity_spec(entry_id: &str, device_id: &Value, m: &Metric) -> Value {
    let d = &m.def;
    json!({
        "domain": "sensor",
        "unique_id": format!("{entry_id}-{}", d.key),
        "name": d.name(language()),
        "device_id": device_id,
        "icon": d.icon,
        "device_class": d.device_class,
        "unit_of_measurement": d.unit,
        "state_class": d.state_class,
        "entity_category": if d.diagnostic { Some("diagnostic") } else { None },
        "suggested_object_id": format!("{DOMAIN}_{}", d.key),
        "disabled_by_default": d.disabled_by_default,
    })
}

/// Keeps the entities of one entry up to date.
struct Publisher {
    out: Arc<Out>,
    entry_id: String,
    device_id: Value,
    /// Key → entity id, `None` when the user has disabled it.
    entities: HashMap<String, Option<String>>,
}

impl Publisher {
    fn publish(&mut self, metrics: &[Metric]) {
        let mut seen = std::collections::HashSet::new();
        for m in metrics {
            seen.insert(m.def.key.clone());
            if !self.entities.contains_key(&m.def.key) {
                let id = match self.out.call("entity/add", json!({ "entry_id": self.entry_id, "entity": entity_spec(&self.entry_id, &self.device_id, m), "handler": false })) {
                    Ok(r) => r["entity_id"].as_str().map(String::from),
                    Err(e) => {
                        eprintln!("WARN could not add {}: {e}", m.def.key);
                        continue;
                    }
                };
                self.entities.insert(m.def.key.clone(), id);
            }
            if let Some(Some(id)) = self.entities.get(&m.def.key) {
                let attributes = if m.attributes.is_null() { json!({}) } else { m.attributes.clone() };
                if let Err(e) = self.out.call("state/set", json!({ "entity_id": id, "state": m.state, "attributes": attributes })) {
                    eprintln!("WARN could not set {id}: {e}");
                }
            }
        }
        // a figure that could not be read this time (a disk that is gone)
        for (key, id) in &self.entities {
            if let (false, Some(id)) = (seen.contains(key), id) {
                let _ = self.out.call("state/unavailable", json!({ "entity_id": id }));
            }
        }
    }
}

fn setup_entry(out: &Arc<Out>, p: &Value) -> Result<Value, Value> {
    let entry = &p["entry"];
    let entry_id = entry["entry_id"].as_str().ok_or_else(|| err("invalid_argument", "no entry_id"))?.to_string();
    let (interval, per_core) = settings(entry);
    let collector = Arc::new(Mutex::new(Collector::new(&data_dir(), per_core).map_err(|e| err("not_ready", e))?));
    let first = collector.lock().unwrap().read();
    if first.is_empty() {
        return Err(err("not_ready", "no figures could be read"));
    }
    let cpu_brand = first.iter().find(|m| m.def.key == "cpu_usage").and_then(|m| m.attributes["brand"].as_str().map(String::from));
    let device = out
        .call(
            "device/register",
            json!({ "entry_id": entry_id, "device": {
                "identifiers": [[DOMAIN, entry_id]],
                "name": metrics::host(),
                "manufacturer": sysinfo::System::name().ok(),
                "model": cpu_brand,
                "sw_version": sysinfo::System::long_os_version().ok(),
                "hw_version": sysinfo::System::cpu_arch(),
                "entry_type": "service",
            } }),
        )
        .map_err(|e| err("failed", format!("device/register: {e}")))?;
    let mut publisher = Publisher { out: out.clone(), entry_id: entry_id.clone(), device_id: device["id"].clone(), entities: HashMap::new() };
    publisher.publish(&first);
    let _ = out.call(
        "service/register",
        json!({ "entry_id": entry_id, "service": "snapshot", "description": {
            "name": if language().starts_with("da") { "Hent systemressourcer" } else { "Get system resources" },
            "description": if language().starts_with("da") {
                "Læser CPU, hukommelse, diske, netværk og temperatur nu og returnerer det hele."
            } else {
                "Reads CPU, memory, disks, network and temperature now and returns all of it."
            },
            "response": "only",
        } }),
    );

    let (stop, stopped) = mpsc::channel::<()>();
    let poll_collector = collector.clone();
    std::thread::spawn(move || {
        while let Err(mpsc::RecvTimeoutError::Timeout) = stopped.recv_timeout(Duration::from_secs(interval)) {
            let metrics = poll_collector.lock().unwrap().read();
            publisher.publish(&metrics);
        }
    });
    eprintln!("INFO {entry_id}: {} figures, every {interval} s", first.len());
    ENTRIES.lock().unwrap().get_or_insert_with(HashMap::new).insert(entry_id, Running { collector, stop });
    Ok(Value::Null)
}

fn unload_entry(p: &Value) -> Value {
    if let Some(id) = p["entry_id"].as_str() {
        if let Some(r) = ENTRIES.lock().unwrap().as_mut().and_then(|m| m.remove(id)) {
            let _ = r.stop.send(());
        }
    }
    Value::Null
}

fn collector_for(entry_id: Option<&str>) -> Option<Arc<Mutex<Collector>>> {
    let entries = ENTRIES.lock().unwrap();
    let map = entries.as_ref()?;
    entry_id.and_then(|id| map.get(id)).or_else(|| map.values().next()).map(|r| r.collector.clone())
}

fn snapshot(entry_id: Option<&str>) -> Value {
    match collector_for(entry_id) {
        Some(c) => c.lock().unwrap().snapshot(),
        None => Collector::new(&data_dir(), false).map(|mut c| c.snapshot()).unwrap_or_else(|e| json!({ "error": e })),
    }
}

fn handle(out: &Arc<Out>, method: &str, p: &Value) -> Result<Value, Value> {
    match method {
        "initialize" => {
            let _ = INIT.set(Init {
                data_dir: p["data_dir"].as_str().map(PathBuf::from).unwrap_or_else(data_dir),
                language: p["language"].as_str().unwrap_or("en").to_string(),
            });
            eprintln!("INFO {DOMAIN} {} on {} ({})", env!("CARGO_PKG_VERSION"), metrics::host(), sysinfo::System::long_os_version().unwrap_or_default());
            Ok(json!({ "api_version": 1, "options_flow": true }))
        }
        "config_flow" => config_flow(p),
        "options_flow" => options_flow(p),
        "setup_entry" => setup_entry(out, p),
        "unload_entry" => Ok(unload_entry(p)),
        "service/call" => match p["service"].as_str() {
            Some("snapshot") => Ok(snapshot(p["entry_id"].as_str())),
            _ => Err(err("not_supported", "unknown service")),
        },
        "entity/call_service" => Err(err("not_supported", "the sensors take no services")),
        "diagnostics" => Ok(snapshot(p["entry"]["entry_id"].as_str())),
        "remove_device" => Ok(Value::Null),
        "state/changed" => Ok(Value::Null),
        _ => Err(json!({ "code": -32601, "message": format!("unknown method {method}") })),
    }
}

fn main() {
    let out = Arc::new(Out { waiting: Arc::default(), next: AtomicU64::new(0) });
    for line in std::io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        let msg: Value = match serde_json::from_str(&line) {
            Ok(v) => v,
            Err(e) => {
                eprintln!("WARN bad line: {e}");
                continue;
            }
        };
        let Some(method) = msg.get("method").and_then(Value::as_str).map(String::from) else {
            // a reply to one of our calls
            if let Some(tx) = msg["id"].as_u64().and_then(|id| out.waiting.lock().unwrap().remove(&id)) {
                let _ = tx.send(msg);
            }
            continue;
        };
        if method == "shutdown" {
            break;
        }
        // answered on a thread, so calls back to HomewrightHQ get their replies meanwhile
        let out = out.clone();
        std::thread::spawn(move || {
            let res = handle(&out, &method, &msg["params"]);
            if let Some(id) = msg.get("id").filter(|v| !v.is_null()) {
                out.send(match res {
                    Ok(r) => json!({ "jsonrpc": "2.0", "id": id, "result": r }),
                    Err(e) => json!({ "jsonrpc": "2.0", "id": id, "error": e }),
                });
            }
        });
    }
}
