// Датчики: ЦП, память, температура, сеть, диск, батарея — раз в секунду прямо из /proc и /sys
// (никаких процессов; только видеокарта NVIDIA — через nvidia-smi, у AMD всё есть в /sys). История по 120 точек — для графиков бара, всплывашек и виджетов.

use std::collections::VecDeque;
use std::fs;

pub const HIST: usize = 120;

#[derive(Default, Clone)]
pub struct Series {
    pub v: VecDeque<f32>,
}

impl Series {
    pub fn push(&mut self, x: f32) {
        if self.v.len() >= HIST {
            self.v.pop_front();
        }
        self.v.push_back(x);
    }
    pub fn max(&self) -> f32 {
        self.v.iter().copied().fold(0.0, f32::max)
    }
    /// последние n точек (старые — слева); недостающие — нули
    pub fn tail(&self, n: usize) -> Vec<f32> {
        let mut out = vec![0.0; n.saturating_sub(self.v.len())];
        let skip = self.v.len().saturating_sub(n);
        out.extend(self.v.iter().skip(skip));
        out
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Want {
    pub cpu: bool,
    pub mem: bool,
    pub temp: bool,
    pub gpu: bool,
    pub net_rate: bool,
    pub net_link: bool,
    pub disk: bool,
    pub ip: bool,
}

impl Want {
    pub const fn all() -> Self {
        Self { cpu: true, mem: true, temp: true, gpu: true, net_rate: true, net_link: true, disk: true, ip: true }
    }
}

#[derive(Default)]
pub struct Sys {
    pub cpu: f32,
    /// когда был последний замер (для бегущих графиков)
    pub at: Option<std::time::Instant>,
    pub mem: f32,
    pub mem_used: f64,
    pub mem_total: f64,
    pub swap: f32,
    pub temp: f32,
    pub gpu_temp: f32,
    pub gpu_load: f32,
    pub rx: f64,
    pub tx: f64,
    pub disk: f32,
    pub iface: String,
    pub ip: String,
    pub h_cpu: Series,
    pub h_mem: Series,
    pub h_temp: Series,
    pub h_gpu: Series,
    /// загрузка видеокарты (модуль `gpu` в баре со стилем «график»)
    pub h_gpu_load: Series,
    /// видеокарту есть чем спросить: amdgpu в /sys или nvidia-smi
    pub has_gpu: bool,
    pub h_rx: Series,
    pub h_tx: Series,
    pub online: bool,
    /// маршрут по умолчанию идёт через Wi-Fi (значок модуля `net`)
    pub wifi: bool,
    prev_cpu: Option<(u64, u64)>,
    prev_net: Option<(u64, u64, std::time::Instant)>,
    temp_path: Option<String>,
    tick: u64,
    last_disk_tick: Option<u64>,
    last_ip_tick: Option<u64>,
    pub want_gpu: bool,
    gpu_rx: Option<std::sync::mpsc::Receiver<(f32, f32)>>,
    /// AMD (amdgpu): температура и загрузка из /sys, без процессов
    gpu_sys: Option<(String, Option<String>)>,
    /// power/runtime_status карты NVIDIA: на ноутбуке она спит (RTD3), а nvidia-smi её будит
    nv_pm: Option<String>,
    /// дискретная NVIDIA спит: датчики не спрашиваем
    pub gpu_sleep: bool,
    /// батарея ноутбука; None — батареи нет
    pub bat: Option<Bat>,
}

/// датчики amdgpu: hwmon temp1_input (edge) и gpu_busy_percent той же карты
fn find_gpu() -> Option<(String, Option<String>)> {
    for e in fs::read_dir("/sys/class/hwmon").ok()?.flatten() {
        let p = e.path();
        if fs::read_to_string(p.join("name")).unwrap_or_default().trim() != "amdgpu" || !p.join("temp1_input").exists() {
            continue;
        }
        let busy = p.join("device/gpu_busy_percent");
        return Some((p.join("temp1_input").to_string_lossy().into(), busy.exists().then(|| busy.to_string_lossy().into())));
    }
    None
}

/// батарея: заряд, от сети ли, сколько минут до пустой (или до полной при зарядке)
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Bat {
    pub pct: u8,
    /// идёт зарядка
    pub charging: bool,
    /// от сети, но не заряжается: полная или держит порог (Full, Not charging)
    pub plugged: bool,
    pub mins: Option<u32>,
}

/// заряд батарей системы (не мышек и наушников: у них scope=Device); несколько — по энергии,
/// без смешивания несовместимых единиц (µWh vs µAh vs %)
fn read_bat() -> Option<Bat> {
    let (mut e_now, mut e_full, mut e_rate, mut e_cnt) = (0.0f64, 0.0f64, 0.0f64, 0usize);
    let (mut c_now, mut c_full, mut c_rate, mut c_cnt) = (0.0f64, 0.0f64, 0.0f64, 0usize);
    let (mut p_sum, mut p_cnt) = (0.0f64, 0usize);
    let (mut charging, mut plugged, mut discharging) = (false, false, false);
    for e in fs::read_dir("/sys/class/power_supply").ok()?.flatten() {
        let p = e.path();
        let rd = |k: &str| fs::read_to_string(p.join(k)).map(|s| s.trim().to_string()).unwrap_or_default();
        if rd("type") != "Battery" || rd("scope") == "Device" || rd("present") == "0" {
            continue;
        }
        let num = |k: &str| rd(k).parse::<f64>().ok().filter(|v| v.is_finite());
        let pct_one = if let (Some(n), Some(f)) = (num("energy_now"), num("energy_full")) {
            if f <= 0.0 {
                continue;
            }
            e_now += n;
            e_full += f;
            e_rate += num("power_now").unwrap_or(0.0).abs();
            e_cnt += 1;
            n / f * 100.0
        } else if let (Some(n), Some(f)) = (num("charge_now"), num("charge_full")) {
            if f <= 0.0 {
                continue;
            }
            c_now += n;
            c_full += f;
            c_rate += num("current_now").unwrap_or(0.0).abs();
            c_cnt += 1;
            n / f * 100.0
        } else if let Some(c) = num("capacity") {
            c
        } else {
            continue;
        };
        p_sum += pct_one.clamp(0.0, 100.0);
        p_cnt += 1;
        match rd("status").as_str() {
            "Charging" => charging = true,
            "Discharging" => discharging = true,
            "Full" | "Not charging" => plugged = true,
            _ => {}
        }
    }
    if p_cnt == 0 {
        return None;
    }
    // одна батарея разряжается, другая полная — значит, от батареи
    let plugged = plugged && !discharging && !charging;
    let (pct, mins) = if e_cnt == p_cnt && e_full > 0.0 {
        let left = if charging { (e_full - e_now).max(0.0) } else { e_now };
        let m = (e_rate > 0.0 && (charging || discharging)).then(|| (left / e_rate * 60.0).round() as u32).filter(|m| *m > 0 && *m < 100 * 60);
        ((e_now / e_full * 100.0).round().clamp(0.0, 100.0) as u8, m)
    } else if c_cnt == p_cnt && c_full > 0.0 {
        let left = if charging { (c_full - c_now).max(0.0) } else { c_now };
        let m = (c_rate > 0.0 && (charging || discharging)).then(|| (left / c_rate * 60.0).round() as u32).filter(|m| *m > 0 && *m < 100 * 60);
        ((c_now / c_full * 100.0).round().clamp(0.0, 100.0) as u8, m)
    } else {
        ((p_sum / p_cnt as f64).round().clamp(0.0, 100.0) as u8, None)
    };
    Some(Bat { pct, charging, plugged, mins })
}

fn find_temp() -> Option<String> {
    let mut best: Option<(i32, String)> = None;
    for e in fs::read_dir("/sys/class/hwmon").ok()?.flatten() {
        let p = e.path();
        let name = fs::read_to_string(p.join("name")).unwrap_or_default().trim().to_string();
        let rank = match name.as_str() {
            "k10temp" | "zenpower" => 3,
            "coretemp" => 3,
            "cpu_thermal" | "acpitz" => 1,
            _ => 0,
        };
        if rank == 0 {
            continue;
        }
        let input = p.join("temp1_input");
        if input.exists() && best.as_ref().map(|b| b.0 < rank).unwrap_or(true) {
            best = Some((rank, input.to_string_lossy().to_string()));
        }
    }
    best.map(|b| b.1).or_else(|| {
        let p = "/sys/class/thermal/thermal_zone0/temp";
        std::path::Path::new(p).exists().then(|| p.to_string())
    })
}

/// число из строки «Ключ: N kB» файлов /proc (meminfo, status, smaps_rollup)
pub fn kv_num(text: &str, key: &str) -> Option<f64> {
    text.lines().find(|l| l.starts_with(key))?.split_whitespace().nth(1)?.parse().ok()
}

/// видеокарты: папки device у /sys/class/drm/cardN (разъёмы cardN-… — не карты)
pub fn drm_cards() -> Vec<std::path::PathBuf> {
    let Ok(rd) = fs::read_dir("/sys/class/drm") else { return vec![] };
    rd.flatten()
        .filter(|e| e.file_name().to_str().is_some_and(|n| n.starts_with("card") && !n.contains('-')))
        .map(|e| e.path().join("device"))
        .collect()
}

/// карта NVIDIA: файл её состояния питания
fn find_nv_pm() -> Option<String> {
    for d in drm_cards() {
        if fs::read_to_string(d.join("vendor")).unwrap_or_default().trim() == "0x10de" {
            let p = d.join("power/runtime_status");
            return p.exists().then(|| p.to_string_lossy().to_string());
        }
    }
    None
}

impl Sys {
    pub fn new() -> Sys {
        let gpu_sys = find_gpu();
        let has_gpu = gpu_sys.is_some() || crate::doctor::which("nvidia-smi");
        let mut s = Sys { temp_path: find_temp(), gpu_sys, has_gpu, nv_pm: find_nv_pm(), bat: read_bat(), online: true, ..Default::default() };
        s.sample();
        s
    }

    fn read_cpu() -> Option<(u64, u64)> {
        let t = fs::read_to_string("/proc/stat").ok()?;
        let line = t.lines().next()?;
        let f: Vec<u64> = line.split_whitespace().skip(1).filter_map(|x| x.parse().ok()).collect();
        let idle = f.get(3)? + f.get(4).unwrap_or(&0);
        Some((idle, f.iter().sum()))
    }

    fn read_net(&mut self, want_rate: bool) -> (Option<(u64, u64)>, bool) {
        let route = fs::read_to_string("/proc/net/route").unwrap_or_default();
        // интерфейс маршрута по умолчанию
        let iface = route
            .lines()
            .skip(1)
            .find(|l| l.split_whitespace().nth(1) == Some("00000000"))
            .and_then(|l| l.split_whitespace().next())
            .map(String::from);
        self.online = iface.is_some();
        let new_iface = iface.as_deref().unwrap_or("");
        let iface_changed = new_iface != self.iface;
        if iface_changed {
            self.wifi = iface.as_ref().is_some_and(|i| std::path::Path::new("/sys/class/net").join(i).join("wireless").exists());
            // при смене активного интерфейса сбрасываем предыдущие счётчики, чтобы не было ложного пика ГБ/с
            self.prev_net = None;
            self.iface = new_iface.to_string();
        }
        if !want_rate {
            self.prev_net = None;
            return (None, iface_changed);
        }
        let Ok(t) = fs::read_to_string("/proc/net/dev") else {
            return (None, iface_changed);
        };
        let (mut rx, mut tx) = (0u64, 0u64);
        for l in t.lines().skip(2) {
            let Some((name, rest)) = l.split_once(':') else {
                return (None, iface_changed);
            };
            let name = name.trim();
            let use_it = match &iface {
                Some(i) => name == i,
                None => name != "lo",
            };
            if !use_it {
                continue;
            }
            let f: Vec<u64> = rest.split_whitespace().filter_map(|x| x.parse().ok()).collect();
            rx += f.first().copied().unwrap_or(0);
            tx += f.get(8).copied().unwrap_or(0);
        }
        (Some((rx, tx)), iface_changed)
    }

    pub fn sample(&mut self) {
        self.sample_with(Want::all(), false);
    }

    pub fn sample_with(&mut self, want: Want, force_slow: bool) {
        self.tick += 1;
        self.at = Some(std::time::Instant::now());
        self.want_gpu = want.gpu;
        if want.cpu {
            if let Some((idle, total)) = Self::read_cpu() {
                if let Some((pi, pt)) = self.prev_cpu {
                    let dt = total.saturating_sub(pt) as f32;
                    if dt > 0.0 {
                        self.cpu = (1.0 - idle.saturating_sub(pi) as f32 / dt).clamp(0.0, 1.0);
                    }
                }
                self.prev_cpu = Some((idle, total));
            }
            self.h_cpu.push(self.cpu);
        } else {
            // сброс предыдущего замера: при повторном включении не будет всплеска за всё время простоя
            self.prev_cpu = None;
        }
        if want.mem {
            if let Ok(t) = fs::read_to_string("/proc/meminfo") {
                let get = |k: &str| kv_num(&t, k).unwrap_or(0.0);
                let total = get("MemTotal:");
                let avail = get("MemAvailable:");
                if total > 0.0 {
                    self.mem = (1.0 - avail / total) as f32;
                    self.mem_used = (total - avail) / 1048576.0;
                    self.mem_total = total / 1048576.0;
                }
                let st = get("SwapTotal:");
                if st > 0.0 {
                    self.swap = (1.0 - get("SwapFree:") / st) as f32;
                }
            }
            self.h_mem.push(self.mem);
        }
        if want.temp {
            if let Some(p) = &self.temp_path {
                if let Ok(v) = fs::read_to_string(p) {
                    self.temp = v.trim().parse::<f32>().unwrap_or(0.0) / 1000.0;
                }
            }
            self.h_temp.push(self.temp);
        }
        let mut iface_changed = false;
        if want.net_rate || want.net_link || want.ip {
            let (bytes, ic) = self.read_net(want.net_rate);
            iface_changed = ic;
            if want.net_rate {
                if let Some((rx, tx)) = bytes {
                    let now = std::time::Instant::now();
                    if let Some((prx, ptx, pt)) = self.prev_net {
                        let dt = now.duration_since(pt).as_secs_f64().max(0.1);
                        self.rx = rx.saturating_sub(prx) as f64 / dt;
                        self.tx = tx.saturating_sub(ptx) as f64 / dt;
                    }
                    self.prev_net = Some((rx, tx, now));
                }
                self.h_rx.push(self.rx as f32);
                self.h_tx.push(self.tx as f32);
            }
        } else {
            self.prev_net = None;
        }
        // видеокарта: nvidia-smi — процесс, поэтому раз в 3 с и только если нужно
        if let Some(rx) = &self.gpu_rx {
            if let Ok((t, l)) = rx.try_recv() {
                self.gpu_temp = t;
                self.gpu_load = l;
            }
        }
        if let (true, Some((tp, busy))) = (self.want_gpu, &self.gpu_sys) {
            self.gpu_temp = fs::read_to_string(tp).ok().and_then(|v| v.trim().parse::<f32>().ok()).unwrap_or(0.0) / 1000.0;
            self.gpu_load = busy.as_ref().and_then(|b| fs::read_to_string(b).ok()).and_then(|v| v.trim().parse::<f32>().ok()).unwrap_or(0.0) / 100.0;
        } else if self.want_gpu && self.tick.is_multiple_of(3) {
            // спящую дискретку (ноутбук, RTD3) не будим: nvidia-smi раз в 3 с не дал бы ей уснуть
            self.gpu_sleep = self.nv_pm.as_ref().and_then(|p| fs::read_to_string(p).ok()).map(|v| v.trim() == "suspended").unwrap_or(false);
        }
        if self.gpu_sleep {
            self.gpu_temp = 0.0;
            self.gpu_load = 0.0;
        } else if self.want_gpu && self.gpu_sys.is_none() && self.tick.is_multiple_of(3) {
            static GPU_BUSY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
            if !GPU_BUSY.swap(true, std::sync::atomic::Ordering::AcqRel) {
                let (tx, rx) = std::sync::mpsc::channel();
                self.gpu_rx = Some(rx);
                std::thread::spawn(move || {
                    use std::io::Read;
                    let mut cmd = std::process::Command::new("nvidia-smi");
                    cmd.args(["--query-gpu=temperature.gpu,utilization.gpu", "--format=csv,noheader,nounits"])
                        .stdin(std::process::Stdio::null())
                        .stdout(std::process::Stdio::piped())
                        .stderr(std::process::Stdio::null());
                    if let Ok(mut ch) = crate::proc::owned(&mut cmd).spawn() {
                        let out_pipe = ch.stdout.take();
                        let reader = out_pipe.map(|mut p| {
                            std::thread::spawn(move || {
                                let mut s = String::new();
                                let _ = p.by_ref().take(65_536).read_to_string(&mut s);
                                s
                            })
                        });
                        let end = std::time::Instant::now() + std::time::Duration::from_secs(2);
                        let ok = loop {
                            match ch.try_wait() {
                                Ok(Some(st)) => break st.success(),
                                Ok(None) if std::time::Instant::now() < end => std::thread::sleep(std::time::Duration::from_millis(25)),
                                _ => {
                                    let _ = ch.kill();
                                    let _ = ch.wait();
                                    break false;
                                }
                            }
                        };
                        if ok {
                            if let Some(s) = reader.and_then(|r| r.join().ok()) {
                                // на multi-GPU берём первую строку
                                if let Some(first) = s.lines().next() {
                                    let mut it = first.trim().split(',').map(|x| x.trim().parse::<f32>().unwrap_or(0.0));
                                    let t = it.next().unwrap_or(0.0);
                                    let l = (it.next().unwrap_or(0.0) / 100.0).clamp(0.0, 1.0);
                                    let _ = tx.send((t, l));
                                }
                            }
                        }
                    }
                    GPU_BUSY.store(false, std::sync::atomic::Ordering::Release);
                });
            }
        }
        // батарея меняется медленно: раз в 5 с (и сразу, если её вставили/вынули — тоже за 5 с)
        if self.tick.is_multiple_of(5) {
            self.bat = read_bat();
        }
        if want.disk && (force_slow || self.last_disk_tick.is_none_or(|t| self.tick.saturating_sub(t) >= 30)) {
            if let Ok(st) = nix_statvfs("/") {
                self.disk = st;
            }
            self.last_disk_tick = Some(self.tick);
        }
        if want.ip && (force_slow || iface_changed || self.last_ip_tick.is_none_or(|t| self.tick.saturating_sub(t) >= 30)) {
            self.ip = local_ip(&self.iface);
            self.last_ip_tick = Some(self.tick);
        }
        if self.want_gpu {
            self.h_gpu.push(self.gpu_temp);
            self.h_gpu_load.push(self.gpu_load);
        }
    }

    pub fn series(&self, src: &str) -> (&Series, f32) {
        // источник и «полная шкала» для графика
        match src {
            "ram" => (&self.h_mem, 1.0),
            "temp" => (&self.h_temp, 100.0),
            "gpu" => (&self.h_gpu, 100.0),
            "gpu_load" => (&self.h_gpu_load, 1.0),
            "rx" => (&self.h_rx, self.h_rx.max().max(64.0 * 1024.0)),
            "tx" => (&self.h_tx, self.h_tx.max().max(64.0 * 1024.0)),
            _ => (&self.h_cpu, 1.0),
        }
    }
}

fn nix_statvfs(path: &str) -> Result<f32, ()> {
    let (total, free) = yami_px::os::statvfs_bytes(std::path::Path::new(path)).ok_or(())?;
    Ok(if total > 0.0 { (1.0 - free / total) as f32 } else { 0.0 })
}

/// IPv4 интерфейса — из getifaddrs (netlink), без процесса `ip` в нити Wayland
fn local_ip(iface: &str) -> String {
    if iface.is_empty() {
        return String::new();
    }
    yami_px::os::ipv4_for_iface(iface)
}

/// 1536 → «1.5K», в байтах в секунду
pub fn rate(b: f64) -> String {
    if b < 1024.0 {
        format!("{:.0}B", b)
    } else if b < 1024.0 * 1024.0 {
        format!("{:.0}K", b / 1024.0)
    } else if b < 1024.0 * 1024.0 * 1024.0 {
        format!("{:.1}M", b / 1048576.0)
    } else {
        format!("{:.1}G", b / 1073741824.0)
    }
}

/// своя память, МБ (настройки: «о шелле» и подпись слева): PSS — честная доля общих страниц,
/// как её меряют в README; без smaps_rollup (старое ядро) — RSS
pub fn self_mem_mb() -> f32 {
    let get = |f: &str, k: &str| fs::read_to_string(f).ok().and_then(|t| kv_num(&t, k));
    get("/proc/self/smaps_rollup", "Pss:").or_else(|| get("/proc/self/status", "VmRSS:")).map(|kb| kb as f32 / 1024.0).unwrap_or(0.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sample_with_empty_want_skips_sensors_and_clears_deltas() {
        let mut s = Sys {
            prev_cpu: Some((10, 20)),
            prev_net: Some((100, 200, std::time::Instant::now())),
            ..Default::default()
        };
        s.sample_with(Want::default(), false);
        assert!(s.prev_cpu.is_none());
        assert!(s.prev_net.is_none());
        assert!(s.h_cpu.v.is_empty());
        assert!(s.h_mem.v.is_empty());
        assert!(s.h_temp.v.is_empty());
        assert!(s.h_rx.v.is_empty());
        assert!(s.h_tx.v.is_empty());
        assert!(s.h_gpu.v.is_empty());
        assert!(s.h_gpu_load.v.is_empty());
    }

    #[test]
    fn sample_with_selective_want_updates_only_requested_series() {
        let mut s = Sys::default();
        s.sample_with(Want { cpu: true, mem: true, ..Default::default() }, false);
        assert_eq!(s.h_cpu.v.len(), 1);
        assert_eq!(s.h_mem.v.len(), 1);
        assert!(s.prev_cpu.is_some());
        assert!(s.h_temp.v.is_empty());
        assert!(s.h_rx.v.is_empty());
        assert!(s.h_tx.v.is_empty());
        assert!(s.h_gpu.v.is_empty());
        assert!(s.h_gpu_load.v.is_empty());
    }
}
