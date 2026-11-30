//! Reading the figures. Everything comes from `sysinfo`, so the same code
//! runs on Linux, Windows and macOS. A figure the system does not give (no
//! temperature sensor, no swap, the plugin sandbox hiding the process list)
//! is simply left out of a reading.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use sysinfo::{Components, CpuRefreshKind, Disks, MemoryRefreshKind, Networks, ProcessRefreshKind, ProcessesToUpdate, RefreshKind, System};

/// How the entity for a figure is made. Names are in Danish and English.
#[derive(Clone, Debug)]
pub struct Def {
    pub key: String,
    pub name_da: String,
    pub name_en: String,
    pub device_class: Option<&'static str>,
    pub unit: Option<&'static str>,
    pub state_class: Option<&'static str>,
    pub icon: Option<&'static str>,
    pub diagnostic: bool,
    pub disabled_by_default: bool,
}

impl Def {
    pub fn name(&self, lang: &str) -> &str {
        if lang.starts_with("da") {
            &self.name_da
        } else {
            &self.name_en
        }
    }
}

/// One figure in a reading.
#[derive(Clone, Debug)]
pub struct Metric {
    pub def: Def,
    pub state: String,
    pub attributes: Value,
}

fn def(key: impl Into<String>, da: impl Into<String>, en: impl Into<String>, unit: Option<&'static str>, icon: Option<&'static str>) -> Def {
    Def {
        key: key.into(),
        name_da: da.into(),
        name_en: en.into(),
        device_class: None,
        unit,
        state_class: Some("measurement"),
        icon,
        diagnostic: false,
        disabled_by_default: false,
    }
}

const MIB: f64 = 1024.0 * 1024.0;
const GIB: f64 = MIB * 1024.0;

fn round(v: f64, decimals: i32) -> f64 {
    let f = 10f64.powi(decimals);
    (v * f).round() / f
}

fn num(v: f64, decimals: i32) -> String {
    let r = round(v, decimals);
    if decimals == 0 {
        format!("{r:.0}")
    } else {
        r.to_string()
    }
}

fn percent(part: u64, total: u64) -> f64 {
    if total == 0 {
        0.0
    } else {
        part as f64 * 100.0 / total as f64
    }
}

/// A disk worth showing: a real file system, once per device.
#[derive(Clone, Debug)]
pub struct DiskInfo {
    pub slug: String,
    pub mount: String,
    pub device: String,
    pub file_system: String,
    pub total: u64,
    pub available: u64,
}

const PSEUDO_FS: &[&str] = &[
    "tmpfs", "devtmpfs", "overlay", "squashfs", "ramfs", "proc", "sysfs", "efivarfs", "devfs", "autofs", "nsfs", "cgroup", "cgroup2", "fuse.lxcfs",
];
const SKIP_MOUNTS: &[&str] = &["/snap", "/boot/efi", "/run", "/dev", "/sys", "/proc", "/System/Volumes", "/private/var/vm", "/var/lib/docker"];

/// `/` → `root`, `C:\` → `c`, `/mnt/data` → `mnt_data`.
pub fn slug(mount: &str) -> String {
    let s: String = mount
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '_' })
        .collect();
    let s = s.split('_').filter(|p| !p.is_empty()).collect::<Vec<_>>().join("_");
    if s.is_empty() {
        "root".into()
    } else {
        s
    }
}

fn keep_disk(fs: &str, mount: &str, total: u64) -> bool {
    total > 0 && !PSEUDO_FS.contains(&fs) && !SKIP_MOUNTS.iter().any(|m| mount == *m || mount.starts_with(&format!("{m}/")))
}

pub struct Collector {
    sys: System,
    networks: Option<Networks>,
    components: Option<Components>,
    disks: Option<Disks>,
    data_dir: PathBuf,
    per_core: bool,
    last_net: Instant,
    /// Whether the process list can be read; not in the Linux sandbox.
    processes: bool,
}

impl Collector {
    /// Reads everything once, waits for the CPU usage to have something to
    /// compare with, and reads the CPU again.
    pub fn new(data_dir: &Path, per_core: bool) -> Result<Self, String> {
        let mut sys = System::new_with_specifics(
            RefreshKind::nothing().with_cpu(CpuRefreshKind::everything()).with_memory(MemoryRefreshKind::everything()),
        )
        .map_err(|e| e.to_string())?;
        let networks = Networks::new_with_refreshed_list().ok();
        let components = Components::new_with_refreshed_list().ok();
        let disks = Disks::new_with_refreshed_list().ok();
        sys.refresh_processes_specifics(ProcessesToUpdate::All, true, ProcessRefreshKind::nothing());
        let processes = sys.processes().len() > 1;
        std::thread::sleep(sysinfo::MINIMUM_CPU_UPDATE_INTERVAL.max(Duration::from_millis(250)));
        sys.refresh_cpu_specifics(CpuRefreshKind::everything());
        Ok(Self { sys, networks, components, disks, data_dir: data_dir.to_path_buf(), per_core, last_net: Instant::now(), processes })
    }

    fn refresh(&mut self) -> f64 {
        self.sys.refresh_cpu_specifics(CpuRefreshKind::everything());
        self.sys.refresh_memory();
        if self.processes {
            self.sys.refresh_processes_specifics(ProcessesToUpdate::All, true, ProcessRefreshKind::nothing());
        }
        if let Some(n) = &mut self.networks {
            n.refresh(true);
        }
        if let Some(c) = &mut self.components {
            c.refresh(true);
        }
        if let Some(d) = &mut self.disks {
            d.refresh(true);
        }
        let now = Instant::now();
        let secs = now.duration_since(self.last_net).as_secs_f64();
        self.last_net = now;
        secs
    }

    pub fn disks(&self) -> Vec<DiskInfo> {
        let mut seen = HashSet::new();
        let mut list: Vec<DiskInfo> = vec![];
        let mut disks: Vec<_> = self.disks.iter().flat_map(|d| d.iter()).collect();
        // the shortest mount point of a device wins, so `/` before a bind mount
        disks.sort_by_key(|d| d.mount_point().as_os_str().len());
        for d in disks {
            let mount = d.mount_point().to_string_lossy().to_string();
            let fs = d.file_system().to_string_lossy().to_string();
            let device = d.name().to_string_lossy().to_string();
            // Docker binds files such as /etc/hosts; they are not disks
            let is_dir = d.mount_point().is_dir() || cfg!(windows);
            if !is_dir || !keep_disk(&fs, &mount, d.total_space()) || !seen.insert(device.clone()) && !device.is_empty() {
                continue;
            }
            list.push(DiskInfo { slug: slug(&mount), mount, device, file_system: fs, total: d.total_space(), available: d.available_space() });
        }
        if list.is_empty() {
            // the sandbox hides the mount table; the data folder's disk can still be measured
            if let Ok(s) = fs4::statvfs(&self.data_dir) {
                if s.total_space() > 0 {
                    list.push(DiskInfo {
                        slug: "data".into(),
                        mount: self.data_dir.to_string_lossy().to_string(),
                        device: String::new(),
                        file_system: String::new(),
                        total: s.total_space(),
                        available: s.available_space(),
                    });
                }
            }
        }
        list
    }

    /// The CPU temperature: the hottest sensor that looks like the CPU's, or
    /// the hottest of all when none does.
    fn cpu_temperature(&self) -> Option<(f64, Value)> {
        let temps: Vec<(String, f32)> = self
            .components
            .iter()
            .flat_map(|c| c.iter())
            .filter_map(|c| c.temperature().filter(|t| t.is_finite() && *t > -40.0 && *t < 150.0).map(|t| (c.label().to_string(), t)))
            .collect();
        let cpu_like = |l: &str| {
            let l = l.to_lowercase();
            ["cpu", "package", "core", "k10temp", "coretemp", "tctl", "soc", "cpu_thermal"].iter().any(|k| l.contains(k))
        };
        let pick = temps.iter().filter(|(l, _)| cpu_like(l)).map(|(_, t)| *t).reduce(f32::max).or_else(|| temps.iter().map(|(_, t)| *t).reduce(f32::max))?;
        let all: serde_json::Map<String, Value> = temps.iter().map(|(l, t)| (l.clone(), json!(round(*t as f64, 1)))).collect();
        Some((pick as f64, json!({ "sensors": all })))
    }

    /// Network traffic in and out per second, all interfaces but loopback.
    fn network_rate(&self, secs: f64) -> Option<(f64, f64, Value)> {
        let mut rx = 0u64;
        let mut tx = 0u64;
        let mut per = serde_json::Map::new();
        for (name, data) in self.networks.iter().flat_map(|n| n.iter()) {
            let name = name.to_string_lossy().to_string();
            let n = name.to_lowercase();
            // loopback, and virtual adapters whose traffic also passes a real one
            if n == "lo" || ["loopback", "veth", "docker", "br-", "virbr", "vethernet", "vmware", "virtualbox", "isatap", "teredo"].iter().any(|p| n.starts_with(p)) {
                continue;
            }
            rx += data.received();
            tx += data.transmitted();
            per.insert(name, json!({ "total_received": data.total_received(), "total_transmitted": data.total_transmitted() }));
        }
        if per.is_empty() || secs <= 0.0 {
            return None;
        }
        Some((rx as f64 / secs / 1000.0, tx as f64 / secs / 1000.0, json!({ "interfaces": per })))
    }

    /// Reads everything again and returns the figures that could be read.
    pub fn read(&mut self) -> Vec<Metric> {
        let secs = self.refresh();
        let mut out = vec![];
        let mut push = |def: Def, state: String, attributes: Value| out.push(Metric { def, state, attributes });

        // CPU
        let cpus = self.sys.cpus();
        if !cpus.is_empty() {
            let per_core: Vec<f64> = cpus.iter().map(|c| round(c.usage() as f64, 1)).collect();
            push(
                def("cpu_usage", "CPU-forbrug", "CPU usage", Some("%"), Some("mdi:cpu-64-bit")),
                num(self.sys.global_cpu_usage() as f64, 1),
                json!({ "cores": cpus.len(), "physical_cores": System::physical_core_count().ok(), "brand": cpus[0].brand().trim(), "per_core": per_core }),
            );
            let freq: Vec<u64> = cpus.iter().map(|c| c.frequency()).filter(|f| *f > 0).collect();
            if !freq.is_empty() {
                let mut d = def("cpu_frequency", "CPU-frekvens", "CPU frequency", Some("MHz"), Some("mdi:speedometer"));
                d.device_class = Some("frequency");
                push(d, num(freq.iter().sum::<u64>() as f64 / freq.len() as f64, 0), json!({ "max": freq.iter().max() }));
            }
            if self.per_core {
                for (i, c) in cpus.iter().enumerate() {
                    let mut d = def(format!("cpu_core_{i}"), format!("CPU-kerne {i}"), format!("CPU core {i}"), Some("%"), Some("mdi:cpu-64-bit"));
                    d.disabled_by_default = true;
                    push(d, num(c.usage() as f64, 1), Value::Null);
                }
            }
        }
        if let Some((t, attrs)) = self.cpu_temperature() {
            let mut d = def("cpu_temperature", "CPU-temperatur", "CPU temperature", Some("°C"), None);
            d.device_class = Some("temperature");
            push(d, num(t, 1), attrs);
        }
        if let Some(l) = load_average() {
            for (key, da, en, v) in [("load_1m", "CPU-belastning (1 min)", "Load (1 min)", l.one), ("load_5m", "CPU-belastning (5 min)", "Load (5 min)", l.five), ("load_15m", "CPU-belastning (15 min)", "Load (15 min)", l.fifteen)] {
                push(def(key, da, en, None, Some("mdi:gauge")), num(v, 2), Value::Null);
            }
        }

        // memory
        let total = self.sys.total_memory();
        if total > 0 {
            let available = self.sys.available_memory();
            let used = total.saturating_sub(available);
            let attrs = json!({ "total_mib": round(total as f64 / MIB, 0) });
            push(def("memory_used_percent", "Hukommelse brugt", "Memory used", Some("%"), Some("mdi:memory")), num(percent(used, total), 1), attrs.clone());
            let mut d = def("memory_used", "Hukommelse i brug", "Memory in use", Some("MiB"), Some("mdi:memory"));
            d.device_class = Some("data_size");
            push(d, num(used as f64 / MIB, 0), attrs.clone());
            let mut d = def("memory_available", "Ledig hukommelse", "Memory available", Some("MiB"), Some("mdi:memory"));
            d.device_class = Some("data_size");
            push(d, num(available as f64 / MIB, 0), attrs);
        }
        let swap = self.sys.total_swap();
        if swap > 0 {
            push(
                def("swap_used_percent", "Swap brugt", "Swap used", Some("%"), Some("mdi:harddisk")),
                num(percent(self.sys.used_swap(), swap), 1),
                json!({ "total_mib": round(swap as f64 / MIB, 0), "used_mib": round(self.sys.used_swap() as f64 / MIB, 0) }),
            );
        }

        // disks
        for d in self.disks() {
            let label = if d.slug == "data" { "(data)".to_string() } else { d.mount.clone() };
            let attrs = json!({ "mount_point": d.mount, "device": d.device, "file_system": d.file_system, "total_gib": round(d.total as f64 / GIB, 1) });
            push(
                def(format!("disk_{}_used_percent", d.slug), format!("Disk {label} brugt"), format!("Disk {label} used"), Some("%"), Some("mdi:harddisk")),
                num(percent(d.total - d.available.min(d.total), d.total), 1),
                attrs.clone(),
            );
            let mut def_free = def(format!("disk_{}_free", d.slug), format!("Disk {label} ledig"), format!("Disk {label} free"), Some("GiB"), Some("mdi:harddisk"));
            def_free.device_class = Some("data_size");
            push(def_free, num(d.available as f64 / GIB, 1), attrs);
        }

        // network
        if let Some((rx, tx, attrs)) = self.network_rate(secs) {
            let mut d = def("network_in", "Netværk ind", "Network in", Some("kB/s"), Some("mdi:download-network"));
            d.device_class = Some("data_rate");
            push(d, num(rx, 1), attrs.clone());
            let mut d = def("network_out", "Netværk ud", "Network out", Some("kB/s"), Some("mdi:upload-network"));
            d.device_class = Some("data_rate");
            push(d, num(tx, 1), attrs);
        }

        // the rest
        if self.processes {
            push(def("processes", "Processer", "Processes", None, Some("mdi:application-cog")), self.sys.processes().len().to_string(), Value::Null);
        }
        if let Some(boot) = last_boot() {
            let mut d = def("last_boot", "Sidste opstart", "Last boot", None, Some("mdi:restart"));
            d.device_class = Some("timestamp");
            d.state_class = None;
            d.diagnostic = true;
            push(d, boot, json!({ "uptime_s": System::uptime().ok() }));
        }
        out
    }

    /// Everything as one JSON object, for the `snapshot` service and the
    /// diagnostics.
    pub fn snapshot(&mut self) -> Value {
        let metrics = self.read();
        let figures: serde_json::Map<String, Value> = metrics
            .iter()
            .map(|m| {
                let v = m.state.parse::<f64>().map(|f| json!(f)).unwrap_or_else(|_| json!(m.state));
                (m.def.key.clone(), json!({ "value": v, "unit": m.def.unit, "attributes": m.attributes }))
            })
            .collect();
        let disks: Vec<Value> = self
            .disks()
            .into_iter()
            .map(|d| json!({ "mount_point": d.mount, "device": d.device, "file_system": d.file_system, "total_bytes": d.total, "available_bytes": d.available }))
            .collect();
        json!({
            "host": host(),
            "os": System::long_os_version().ok(),
            "kernel": System::kernel_version().ok(),
            "arch": System::cpu_arch(),
            "uptime_s": System::uptime().ok(),
            "memory": {
                "total_bytes": self.sys.total_memory(),
                "available_bytes": self.sys.available_memory(),
                "used_bytes": self.sys.total_memory().saturating_sub(self.sys.available_memory()),
                "swap_total_bytes": self.sys.total_swap(),
                "swap_used_bytes": self.sys.used_swap(),
            },
            "disks": disks,
            "figures": figures,
        })
    }
}

pub fn host() -> String {
    System::host_name().ok().filter(|h| !h.is_empty()).unwrap_or_else(|| "localhost".into())
}

/// Windows has no load average.
fn load_average() -> Option<sysinfo::LoadAvg> {
    if cfg!(windows) {
        return None;
    }
    System::load_average().ok()
}

/// The boot time, to the minute so the state does not move with each
/// reading's rounding.
fn last_boot() -> Option<String> {
    let up = System::uptime().ok().filter(|u| *u > 0)?;
    let boot = chrono::Utc::now() - chrono::Duration::seconds(up as i64);
    let ts = boot.timestamp();
    let rounded = chrono::DateTime::from_timestamp(ts - ts.rem_euclid(60), 0)?;
    Some(rounded.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slugs() {
        assert_eq!(slug("/"), "root");
        assert_eq!(slug("C:\\"), "c");
        assert_eq!(slug("/mnt/Data disk"), "mnt_data_disk");
    }

    #[test]
    fn pseudo_disks_are_left_out() {
        assert!(keep_disk("ext4", "/", 10));
        assert!(!keep_disk("tmpfs", "/tmp", 10));
        assert!(!keep_disk("ext4", "/boot/efi", 10));
        assert!(!keep_disk("vfat", "/snap/core/1", 10));
        assert!(keep_disk("ext4", "/snapshots", 10));
        assert!(!keep_disk("ext4", "/", 0));
    }

    #[test]
    fn numbers() {
        assert_eq!(num(12.345, 1), "12.3");
        assert_eq!(num(12.0, 1), "12");
        assert_eq!(num(1234.6, 0), "1235");
    }

    #[test]
    fn reads_this_machine() {
        let dir = std::env::temp_dir();
        let mut c = Collector::new(&dir, true).unwrap();
        let m = c.read();
        let keys: Vec<_> = m.iter().map(|m| m.def.key.as_str()).collect();
        assert!(keys.contains(&"cpu_usage"), "{keys:?}");
        assert!(keys.contains(&"memory_used_percent"), "{keys:?}");
        assert!(keys.iter().any(|k| k.starts_with("disk_")), "{keys:?}");
        let snap = c.snapshot();
        assert!(snap["memory"]["total_bytes"].as_u64().unwrap() > 0);
    }
}
