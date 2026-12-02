//! What the graphics card is doing for this process, so the user can see
//! that the model really runs on it. On Windows through DXGI and the
//! performance counters; on Linux through /sys/class/drm (any card Vulkan
//! can use) and nvidia-smi for NVIDIA ones; elsewhere there is nothing to
//! report.

use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
pub struct GpuStats {
    /// The card's name, as Windows shows it.
    pub name: String,
    /// Video memory this process holds on the card, in bytes.
    pub memory_used: u64,
    /// The card's own memory, in bytes; small or zero for one that shares the
    /// computer's memory.
    pub memory_total: u64,
    /// How busy this process kept the card since the previous sample, 0 to
    /// 100. Unset on the first sample and after a long pause between samples.
    pub usage: Option<f32>,
}

/// A graphics card the computer has, for the first-run setup.
#[derive(Debug, Clone, Serialize)]
pub struct GpuInfo {
    /// The card's name, as Windows shows it.
    pub name: String,
    /// NVIDIA, AMD, Intel... from the PCI vendor id.
    pub vendor: String,
    /// The card's own memory, in bytes; zero or small for one that shares
    /// the computer's memory (most integrated graphics).
    pub vram: u64,
    /// Computer memory the card may borrow, in bytes.
    pub shared_memory: u64,
    /// Driver version as Windows shows it, like "32.0.15.6094".
    pub driver: Option<String>,
    /// Has no memory of its own to speak of.
    pub integrated: bool,
}

/// The computer, as far as the model's speed depends on it.
#[derive(Debug, Clone, Serialize)]
pub struct Hardware {
    /// Every hardware graphics card, the one with most memory first.
    pub gpus: Vec<GpuInfo>,
    /// Logical processors.
    pub cpu_threads: usize,
    /// The computer's memory, in bytes.
    pub ram_total: Option<u64>,
}

/// Looks for the graphics cards and the memory the computer has.
pub fn hardware() -> Hardware {
    Hardware {
        gpus: gpus(),
        cpu_threads: std::thread::available_parallelism().map_or(1, |n| n.get()),
        ram_total: ram_total(),
    }
}

/// Below this a card is treated as sharing the computer's memory.
#[cfg(any(windows, target_os = "linux"))]
const INTEGRATED_BELOW: u64 = 512 << 20;

/// The maker, from the card's PCI vendor id.
#[cfg(any(windows, target_os = "linux"))]
fn vendor(id: u32) -> &'static str {
    match id {
        0x10DE => "NVIDIA",
        0x1002 | 0x1022 => "AMD",
        0x8086 => "Intel",
        0x5143 => "Qualcomm",
        _ => "Desconhecido",
    }
}

#[cfg(any(windows, target_os = "linux"))]
fn gpus() -> Vec<GpuInfo> {
    sys::gpus()
}

#[cfg(not(any(windows, target_os = "linux")))]
fn gpus() -> Vec<GpuInfo> {
    Vec::new()
}

#[cfg(any(windows, target_os = "linux"))]
fn ram_total() -> Option<u64> {
    sys::ram_total()
}

#[cfg(not(any(windows, target_os = "linux")))]
fn ram_total() -> Option<u64> {
    None
}

/// Samples the card this process uses. Keep one and call `sample` every
/// second or two: usage is measured between one call and the next.
#[derive(Default)]
pub struct GpuMonitor {
    #[cfg(windows)]
    usage: Option<sys::Usage>,
}

impl GpuMonitor {
    #[cfg(windows)]
    pub fn sample(&mut self) -> Option<GpuStats> {
        let (name, memory_used, memory_total) = sys::adapter()?;
        let usage = match &mut self.usage {
            Some(usage) => usage.sample(),
            None => {
                self.usage = sys::Usage::open();
                None
            }
        };
        Some(GpuStats { name, memory_used, memory_total, usage })
    }

    /// nvidia-smi and the amdgpu counters are already rates, so nothing has
    /// to be kept between samples.
    #[cfg(target_os = "linux")]
    pub fn sample(&mut self) -> Option<GpuStats> {
        sys::sample()
    }

    #[cfg(not(any(windows, target_os = "linux")))]
    pub fn sample(&mut self) -> Option<GpuStats> {
        None
    }
}

#[cfg(windows)]
mod sys {
    use std::collections::HashMap;
    use std::time::{Duration, Instant};

    use windows::core::{w, Interface, PCWSTR};
    use windows::Win32::Graphics::Dxgi::{
        CreateDXGIFactory1, IDXGIAdapter3, IDXGIDevice, IDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, DXGI_MEMORY_SEGMENT_GROUP_LOCAL,
        DXGI_QUERY_VIDEO_MEMORY_INFO,
    };
    use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};

    use super::{vendor, GpuInfo, INTEGRATED_BELOW};
    use windows::Win32::System::Performance::{
        PdhAddEnglishCounterW, PdhCloseQuery, PdhCollectQueryData, PdhGetFormattedCounterArrayW, PdhOpenQueryW, PDH_FMT_COUNTERVALUE_ITEM_W, PDH_FMT_DOUBLE,
        PDH_HCOUNTER, PDH_HQUERY, PDH_MORE_DATA,
    };

    /// Samples further apart than this say little about "now".
    const STALE: Duration = Duration::from_secs(10);

    /// "32.0.15.6094" from the 64-bit version Windows keeps for a driver.
    fn driver_version(v: i64) -> String {
        let v = v as u64;
        format!("{}.{}.{}.{}", v >> 48, (v >> 32) & 0xFFFF, (v >> 16) & 0xFFFF, v & 0xFFFF)
    }

    /// Every hardware adapter, the one with most dedicated memory first.
    pub fn gpus() -> Vec<GpuInfo> {
        let mut found = Vec::new();
        unsafe {
            let Ok(factory) = CreateDXGIFactory1::<IDXGIFactory1>() else { return found };
            for i in 0.. {
                let Ok(adapter) = factory.EnumAdapters1(i) else { break };
                let Ok(desc) = adapter.GetDesc1() else { continue };
                if desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0 {
                    continue;
                }
                let driver = adapter.CheckInterfaceSupport(&IDXGIDevice::IID).ok().map(driver_version);
                let vram = desc.DedicatedVideoMemory as u64;
                found.push(GpuInfo {
                    name: String::from_utf16_lossy(&desc.Description).trim_end_matches('\0').trim().to_string(),
                    vendor: vendor(desc.VendorId).into(),
                    vram,
                    shared_memory: desc.SharedSystemMemory as u64,
                    driver,
                    integrated: vram < INTEGRATED_BELOW,
                });
            }
        }
        found.sort_by_key(|g| std::cmp::Reverse(g.vram));
        found
    }

    pub fn ram_total() -> Option<u64> {
        let mut status = MEMORYSTATUSEX { dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
        unsafe { GlobalMemoryStatusEx(&mut status).ok()? };
        Some(status.ullTotalPhys)
    }

    /// Name, memory this process holds and total memory of the card this
    /// process uses the most; the first one when it uses none.
    pub fn adapter() -> Option<(String, u64, u64)> {
        let mut best: Option<(String, u64, u64)> = None;
        unsafe {
            let factory: IDXGIFactory1 = CreateDXGIFactory1().ok()?;
            for i in 0.. {
                let Ok(adapter) = factory.EnumAdapters1(i) else { break };
                let Ok(desc) = adapter.GetDesc1() else { continue };
                if desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0 {
                    continue;
                }
                let Ok(adapter) = adapter.cast::<IDXGIAdapter3>() else { continue };
                let mut memory = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
                if adapter.QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut memory).is_err() {
                    continue;
                }
                if best.as_ref().is_none_or(|(_, used, _)| memory.CurrentUsage > *used) {
                    let name = String::from_utf16_lossy(&desc.Description);
                    best = Some((name.trim_end_matches('\0').trim().to_string(), memory.CurrentUsage, desc.DedicatedVideoMemory as u64));
                }
            }
        }
        best
    }

    /// The performance counters Task Manager reads for its GPU column.
    pub struct Usage {
        query: PDH_HQUERY,
        counter: PDH_HCOUNTER,
        /// How the counters of this process begin.
        prefix: String,
        sampled: Instant,
    }

    // The handles are not tied to the thread that opened them.
    unsafe impl Send for Usage {}

    impl Usage {
        pub fn open() -> Option<Self> {
            unsafe {
                let mut query = PDH_HQUERY::default();
                if PdhOpenQueryW(PCWSTR::null(), 0, &mut query) != 0 {
                    return None;
                }
                let mut counter = PDH_HCOUNTER::default();
                // One instance per process, card and engine (3D, copy, video...).
                if PdhAddEnglishCounterW(query, w!("\\GPU Engine(*)\\Utilization Percentage"), 0, &mut counter) != 0 {
                    PdhCloseQuery(query);
                    return None;
                }
                // A rate needs two samples; this is the first.
                PdhCollectQueryData(query);
                Some(Self { query, counter, prefix: format!("pid_{}_", std::process::id()), sampled: Instant::now() })
            }
        }

        pub fn sample(&mut self) -> Option<f32> {
            let stale = self.sampled.elapsed() > STALE;
            self.sampled = Instant::now();
            unsafe {
                if PdhCollectQueryData(self.query) != 0 || stale {
                    return None;
                }
                let (mut size, mut count) = (0u32, 0u32);
                if PdhGetFormattedCounterArrayW(self.counter, PDH_FMT_DOUBLE, &mut size, &mut count, None) != PDH_MORE_DATA {
                    return None;
                }
                // The items come first and their names after, in one buffer
                // that must be aligned for the items.
                let mut buffer = vec![0u64; (size as usize).div_ceil(8)];
                let items = buffer.as_mut_ptr().cast::<PDH_FMT_COUNTERVALUE_ITEM_W>();
                if PdhGetFormattedCounterArrayW(self.counter, PDH_FMT_DOUBLE, &mut size, &mut count, Some(items)) != 0 {
                    return None;
                }
                // Engines of one kind add up; the busiest kind is the usage,
                // as in Task Manager.
                let mut by_engine: HashMap<String, f64> = HashMap::new();
                for item in std::slice::from_raw_parts(items, count as usize) {
                    let Ok(name) = item.szName.to_string() else { continue };
                    if !name.starts_with(&self.prefix) {
                        continue;
                    }
                    let engine = name.rsplit("engtype_").next().unwrap_or_default().to_string();
                    *by_engine.entry(engine).or_default() += item.FmtValue.Anonymous.doubleValue;
                }
                Some(by_engine.into_values().fold(0.0, f64::max).min(100.0) as f32)
            }
        }
    }

    impl Drop for Usage {
        fn drop(&mut self) {
            unsafe {
                PdhCloseQuery(self.query);
            }
        }
    }
}

#[cfg(target_os = "linux")]
mod sys {
    use std::process::Command;

    use super::{vendor, GpuInfo, GpuStats, INTEGRATED_BELOW};

    const MIB: u64 = 1 << 20;

    /// The output of nvidia-smi, or nothing without an NVIDIA driver. Under
    /// WSL it lives outside the PATH.
    fn smi(args: &[&str]) -> Option<String> {
        for program in ["nvidia-smi", "/usr/lib/wsl/lib/nvidia-smi"] {
            match Command::new(program).args(args).output() {
                Ok(out) if out.status.success() => return String::from_utf8(out.stdout).ok(),
                Ok(_) => return None,
                Err(_) => continue,
            }
        }
        None
    }

    /// One line per card, the fields separated by commas. "[N/A]" and the
    /// like become nothing.
    fn rows(text: &str) -> impl Iterator<Item = Vec<Option<&str>>> {
        text.lines().filter(|l| !l.trim().is_empty()).map(|l| {
            l.split(',').map(str::trim).map(|f| (!f.is_empty() && !f.starts_with('[')).then_some(f)).collect()
        })
    }

    fn mib(field: Option<&str>) -> Option<u64> {
        field?.parse::<u64>().ok().map(|m| m * MIB)
    }

    const DRM: &str = "/sys/class/drm";

    /// A number in a sysfs file, decimal or "0x" hex.
    fn read_num(path: &std::path::Path) -> Option<u64> {
        let text = std::fs::read_to_string(path).ok()?;
        let text = text.trim();
        match text.strip_prefix("0x") {
            Some(hex) => u64::from_str_radix(hex, 16).ok(),
            None => text.parse().ok(),
        }
    }

    /// The PCI cards the kernel's display subsystem knows: the directory of
    /// each ("/sys/class/drm/card0/device") and its vendor id. Outputs such
    /// as "card0-HDMI-A-1" are not cards.
    fn drm_cards() -> Vec<(std::path::PathBuf, u32)> {
        let Ok(entries) = std::fs::read_dir(DRM) else { return Vec::new() };
        let mut cards: Vec<_> = entries
            .flatten()
            .filter(|e| {
                let name = e.file_name();
                let name = name.to_string_lossy();
                name.strip_prefix("card").is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
            })
            .filter_map(|e| {
                let device = e.path().join("device");
                Some((device.clone(), read_num(&device.join("vendor"))? as u32))
            })
            .collect();
        cards.sort();
        cards
    }

    /// The model name lspci knows for a PCI address, if lspci is installed.
    fn lspci_name(device: &std::path::Path) -> Option<String> {
        let address = std::fs::canonicalize(device).ok()?.file_name()?.to_string_lossy().into_owned();
        let out = Command::new("lspci").args(["-mm", "-s", &address]).output().ok()?;
        // 0000:01:00.0 "VGA compatible controller" "Vendor" "Model" ...
        let line = String::from_utf8(out.stdout).ok()?;
        line.split('"').nth(5).map(str::trim).filter(|n| !n.is_empty()).map(str::to_string)
    }

    /// Every card Vulkan may run on, the one with most memory first.
    /// NVIDIA cards come from nvidia-smi (name, memory, driver), which also
    /// sees them under WSL, where there is no /sys/class/drm; the others
    /// from sysfs.
    pub fn gpus() -> Vec<GpuInfo> {
        let mut found: Vec<GpuInfo> = Vec::new();
        if let Some(text) = smi(&["--query-gpu=name,memory.total,driver_version", "--format=csv,noheader,nounits"]) {
            found.extend(rows(&text).filter_map(|f| {
                let vram = mib(f.get(1).copied().flatten()).unwrap_or(0);
                Some(GpuInfo {
                    name: f.first().copied().flatten()?.to_string(),
                    vendor: "NVIDIA".into(),
                    vram,
                    shared_memory: 0,
                    driver: f.get(2).copied().flatten().map(str::to_string),
                    integrated: vram < INTEGRATED_BELOW,
                })
            }));
        }
        // Asked before the loop adds the others, or one AMD card would hide an NVIDIA one.
        let smi_listed_nvidia = !found.is_empty();
        for (device, id) in drm_cards() {
            // nvidia-smi has them, unless the driver is not the proprietary one.
            if id == 0x10DE && smi_listed_nvidia {
                continue;
            }
            let vram = read_num(&device.join("mem_info_vram_total")).unwrap_or(0);
            let name = lspci_name(&device).unwrap_or_else(|| format!("Placa de vídeo {}", vendor(id)));
            found.push(GpuInfo {
                name,
                vendor: vendor(id).into(),
                vram,
                shared_memory: 0,
                driver: None,
                integrated: vram < INTEGRATED_BELOW,
            });
        }
        found.sort_by_key(|g| std::cmp::Reverse(g.vram));
        found
    }

    pub fn ram_total() -> Option<u64> {
        let info = std::fs::read_to_string("/proc/meminfo").ok()?;
        let line = info.lines().find(|l| l.starts_with("MemTotal:"))?;
        let kib: u64 = line.split_whitespace().nth(1)?.parse().ok()?;
        Some(kib * 1024)
    }

    /// An NVIDIA card through nvidia-smi, else an AMD one through its sysfs
    /// counters. Others report nothing.
    pub fn sample() -> Option<GpuStats> {
        sample_nvidia().or_else(sample_amd)
    }

    /// The whole card's usage and memory, as the amdgpu driver counts them;
    /// it does not say what is this process's.
    fn sample_amd() -> Option<GpuStats> {
        let (device, _) = drm_cards().into_iter().find(|(d, id)| *id == 0x1002 && d.join("mem_info_vram_total").exists())?;
        Some(GpuStats {
            name: lspci_name(&device).unwrap_or_else(|| "AMD".into()),
            memory_used: read_num(&device.join("mem_info_vram_used")).unwrap_or(0),
            memory_total: read_num(&device.join("mem_info_vram_total")).unwrap_or(0),
            usage: read_num(&device.join("gpu_busy_percent")).map(|p| p as f32),
        })
    }

    /// The card this process holds memory on, the first one when none; its
    /// usage is the whole card's, which nvidia-smi gives without asking for
    /// per-process accounting.
    fn sample_nvidia() -> Option<GpuStats> {
        let cards = smi(&["--query-gpu=uuid,name,memory.total,utilization.gpu", "--format=csv,noheader,nounits"])?;
        let cards: Vec<Vec<Option<&str>>> = rows(&cards).collect();
        let pid = std::process::id().to_string();
        // Under WSL the processes are not listed; the memory stays unknown (zero).
        let apps = smi(&["--query-compute-apps=pid,gpu_uuid,used_memory", "--format=csv,noheader,nounits"]).unwrap_or_default();
        let mine: Vec<(String, u64)> = rows(&apps)
            .filter(|f| f.first().copied().flatten() == Some(pid.as_str()))
            .filter_map(|f| Some((f.get(1).copied().flatten()?.to_string(), mib(f.get(2).copied().flatten()).unwrap_or(0))))
            .collect();
        let used = |uuid: Option<&str>| mine.iter().filter(|(u, _)| Some(u.as_str()) == uuid).map(|(_, m)| m).sum::<u64>();
        let card = cards.iter().rev().max_by_key(|f| used(f.first().copied().flatten()))?;
        Some(GpuStats {
            name: card.get(1).copied().flatten()?.to_string(),
            memory_used: used(card.first().copied().flatten()),
            memory_total: mib(card.get(2).copied().flatten()).unwrap_or(0),
            usage: card.get(3).copied().flatten().and_then(|u| u.parse().ok()),
        })
    }

    #[cfg(test)]
    mod tests {
        #[test]
        fn reads_the_fields() {
            let text = "NVIDIA GeForce RTX 2060, 6144, 560.94\nTesla T4, [N/A], \n";
            let rows: Vec<_> = super::rows(text).collect();
            assert_eq!(rows[0], [Some("NVIDIA GeForce RTX 2060"), Some("6144"), Some("560.94")]);
            assert_eq!(rows[1], [Some("Tesla T4"), None, None]);
            assert_eq!(super::mib(rows[0][1]), Some(6144 << 20));
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn finds_the_computer() {
        let hw = super::hardware();
        println!("{hw:#?}");
        assert!(hw.cpu_threads >= 1);
        #[cfg(any(windows, target_os = "linux"))]
        assert!(hw.ram_total.is_some_and(|r| r > 0));
        // Sorted: the card with most memory first.
        assert!(hw.gpus.windows(2).all(|w| w[0].vram >= w[1].vram));
    }
}
