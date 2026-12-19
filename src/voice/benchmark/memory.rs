#[derive(Clone, Copy, Debug, Default, serde::Serialize)]
pub(super) struct Usage {
    pub(super) dedicated_bytes: Option<u64>,
    pub(super) shared_bytes: Option<u64>,
}

pub(super) struct Memory {
    #[cfg(target_os = "linux")]
    probe: linux::Probe,
    #[cfg(windows)]
    query: Option<pdh::Query>,
}

impl Memory {
    pub(super) fn new(pid: u32) -> Self {
        #[cfg(not(any(target_os = "linux", windows)))]
        let _ = pid;
        Self {
            #[cfg(target_os = "linux")]
            probe: linux::Probe::new(pid),
            #[cfg(windows)]
            query: pdh::Query::open(pid),
        }
    }

    pub(super) fn sample(&mut self) -> Option<Usage> {
        #[cfg(target_os = "linux")]
        let usage = self.probe.sample();
        #[cfg(windows)]
        let usage = self.query.as_mut()?.sample()?;
        #[cfg(not(any(target_os = "linux", windows)))]
        let usage = Usage::default();
        (usage.dedicated_bytes.is_some() || usage.shared_bytes.is_some()).then_some(usage)
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use std::{
        cell::OnceCell,
        collections::{HashMap, HashSet},
        fs,
        io::Read,
    };

    use nvml_wrapper::{Nvml, enums::device::UsedGpuMemory, struct_wrappers::device::ProcessInfo};

    use super::Usage;

    pub(super) struct Probe {
        pid: u32,
        fdinfo: String,
        buffer: String,
        nvml: OnceCell<Option<Nvml>>,
    }

    impl Probe {
        pub(super) fn new(pid: u32) -> Self {
            Self {
                pid,
                fdinfo: format!("/proc/{pid}/fdinfo"),
                buffer: String::new(),
                nvml: OnceCell::new(),
            }
        }

        pub(super) fn sample(&mut self) -> Usage {
            let mut drm = Drm::default();
            if let Ok(entries) = fs::read_dir(&self.fdinfo) {
                for entry in entries.flatten() {
                    self.buffer.clear();
                    if fs::File::open(entry.path())
                        .and_then(|mut file| file.read_to_string(&mut self.buffer))
                        .is_ok()
                    {
                        drm.record(&self.buffer);
                    }
                }
            }
            if drm.usage.dedicated_bytes.is_none()
                && let Some(nvml) = self.nvml.get_or_init(|| Nvml::init().ok())
            {
                drm.usage.dedicated_bytes = nvidia(nvml, self.pid);
            }
            drm.usage
        }
    }

    fn nvidia(nvml: &Nvml, pid: u32) -> Option<u64> {
        let find = |processes: Vec<ProcessInfo>| {
            processes.into_iter().find_map(|p| match p.used_gpu_memory {
                UsedGpuMemory::Used(bytes) if p.pid == pid => Some(bytes),
                _ => None,
            })
        };
        let mut total = None;
        for index in 0..nvml.device_count().ok()? {
            let Ok(device) = nvml.device_by_index(index) else {
                continue;
            };
            // A PID with both graphics and compute contexts appears in both lists.
            if let Some(bytes) = device
                .running_graphics_processes()
                .ok()
                .and_then(find)
                .or_else(|| device.running_compute_processes().ok().and_then(find))
            {
                total = Some(total.unwrap_or(0u64).checked_add(bytes)?);
            }
        }
        total
    }

    #[derive(Default)]
    struct Drm {
        seen: HashSet<(String, u64)>,
        usage: Usage,
    }

    impl Drm {
        fn record(&mut self, info: &str) {
            let mut device = "";
            let mut client = None;
            let mut regions = HashMap::new();
            for (key, value) in info.lines().filter_map(|line| line.split_once(':')) {
                let value = value.trim();
                if key == "drm-client-id" {
                    client = value.parse().ok();
                } else if key == "drm-pdev" {
                    device = value;
                } else if let Some(region) = key.strip_prefix("drm-resident-") {
                    regions.insert(region, value);
                } else if let Some(region) = key.strip_prefix("drm-memory-") {
                    // amdgpu's legacy alias. drm-total-* includes unbacked allocations.
                    regions.entry(region).or_insert(value);
                }
            }
            // A dup'd fd identifies the same client. IDs can be scoped to a PCI device.
            let Some(client) = client else { return };
            if regions.is_empty() || !self.seen.insert((device.to_owned(), client)) {
                return;
            }
            for (region, value) in regions {
                let field = match region.trim_end_matches(|c: char| c.is_ascii_digit()) {
                    "vram" | "local" => &mut self.usage.dedicated_bytes,
                    "gtt" | "system" | "cpu" | "memory" => &mut self.usage.shared_bytes,
                    _ => continue,
                };
                if let Some(bytes) = bytes(value) {
                    *field = field.unwrap_or(0).checked_add(bytes);
                }
            }
        }
    }

    fn bytes(value: &str) -> Option<u64> {
        let mut words = value.split_ascii_whitespace();
        let amount: u64 = words.next()?.parse().ok()?;
        let multiplier = match (words.next(), words.next()) {
            (None | Some("B"), None) => 1,
            (Some("KiB"), None) => 1024,
            (Some("MiB"), None) => 1024 * 1024,
            _ => return None,
        };
        amount.checked_mul(multiplier)
    }

    #[cfg(test)]
    mod tests {
        use super::Drm;

        #[test]
        fn deduplicates_clients_per_device_and_legacy_region_aliases() {
            let mut drm = Drm::default();
            let fd = "drm-pdev: 0000:03:00.0\ndrm-client-id: 8\ndrm-memory-vram: 1024 KiB\n\
                      drm-resident-vram: 1 MiB\ndrm-resident-gtt: 2 KiB\ndrm-memory-gtt: 2 KiB\n\
                      drm-shared-vram: 64 KiB\ndrm-total-vram: 8 MiB";
            drm.record(fd);
            drm.record(fd);
            drm.record(
                "drm-pdev: 0000:04:00.0\ndrm-client-id: 8\ndrm-resident-local0: 4096\n\
                        drm-resident-local1: 8 KiB\ndrm-resident-system: 12",
            );
            drm.record("drm-pdev: 0000:03:00.0\ndrm-client-id: 9\ndrm-memory-cpu: 4 KiB");
            assert_eq!(drm.usage.dedicated_bytes, Some(1024 * 1024 + 12288));
            assert_eq!(drm.usage.shared_bytes, Some(6144 + 12));
        }

        #[test]
        fn distinguishes_unavailable_from_zero_residency() {
            let mut drm = Drm::default();
            drm.record("drm-memory-vram: 4 MiB");
            drm.record(
                "drm-client-id: 4\ndrm-memory-vram: 2 MB\ndrm-resident-vram0: 0x10\n\
                        drm-resident-local: 18446744073709551615 MiB\ndrm-total-system: 1 MiB",
            );
            assert_eq!(drm.usage.dedicated_bytes, None);
            assert_eq!(drm.usage.shared_bytes, None);
            drm.record("drm-client-id: 5\ndrm-resident-vram0: 0");
            assert_eq!(drm.usage.dedicated_bytes, Some(0));
        }
    }
}

#[cfg(windows)]
mod pdh {
    use std::{ffi::CStr, ptr};

    use windows_sys::Win32::System::Performance::{
        PDH_CSTATUS_NEW_DATA, PDH_CSTATUS_VALID_DATA, PDH_HCOUNTER, PDH_HQUERY, PDH_MORE_DATA,
        PDH_RAW_COUNTER_ITEM_A, PdhAddEnglishCounterA, PdhCloseQuery, PdhCollectQueryData,
        PdhGetRawCounterArrayA, PdhOpenQueryA,
    };

    use super::Usage;

    pub(super) struct Query {
        handle: PDH_HQUERY,
        dedicated: Option<PDH_HCOUNTER>,
        shared: Option<PDH_HCOUNTER>,
        prefix: String,
        items: Vec<PDH_RAW_COUNTER_ITEM_A>,
    }

    impl Query {
        pub(super) fn open(pid: u32) -> Option<Self> {
            let mut handle = ptr::null_mut();
            // The query owns both counters until PdhCloseQuery.
            if unsafe { PdhOpenQueryA(ptr::null(), 0, &mut handle) } != 0 {
                return None;
            }
            let add = |path: &CStr| {
                let mut counter = ptr::null_mut();
                let status =
                    unsafe { PdhAddEnglishCounterA(handle, path.as_ptr().cast(), 0, &mut counter) };
                (status == 0).then_some(counter)
            };
            Some(Self {
                handle,
                dedicated: add(cr"\GPU Process Memory(*)\Dedicated Usage"),
                shared: add(cr"\GPU Process Memory(*)\Shared Usage"),
                prefix: format!("pid_{pid}_"),
                items: Vec::new(),
            })
        }

        pub(super) fn sample(&mut self) -> Option<Usage> {
            if unsafe { PdhCollectQueryData(self.handle) } != 0 {
                return None;
            }
            Some(Usage {
                dedicated_bytes: self.dedicated.and_then(|counter| self.read(counter)),
                shared_bytes: self.shared.and_then(|counter| self.read(counter)),
            })
        }

        fn read(&mut self, counter: PDH_HCOUNTER) -> Option<u64> {
            let (mut size, mut count) = (0, 0);
            // PDH measures in bytes, including the instance names after the aligned item array.
            if unsafe { PdhGetRawCounterArrayA(counter, &mut size, &mut count, ptr::null_mut()) }
                != PDH_MORE_DATA
            {
                return None;
            }
            let len = (size as usize).div_ceil(size_of::<PDH_RAW_COUNTER_ITEM_A>());
            self.items.resize_with(len, Default::default);
            if unsafe {
                PdhGetRawCounterArrayA(counter, &mut size, &mut count, self.items.as_mut_ptr())
            } != 0
            {
                return None;
            }
            let mut total = None;
            for item in self.items.get(..count as usize)? {
                if item.szName.is_null()
                    || !matches!(
                        item.RawValue.CStatus,
                        PDH_CSTATUS_VALID_DATA | PDH_CSTATUS_NEW_DATA
                    )
                {
                    continue;
                }
                // PDH's NUL-terminated names point into this buffer until the next read.
                let name = unsafe { CStr::from_ptr(item.szName.cast()) };
                if name.to_bytes().starts_with(self.prefix.as_bytes()) {
                    let bytes = u64::try_from(item.RawValue.FirstValue).ok()?;
                    total = Some(total.unwrap_or(0u64).checked_add(bytes)?);
                }
            }
            total
        }
    }

    impl Drop for Query {
        fn drop(&mut self) {
            unsafe { PdhCloseQuery(self.handle) };
        }
    }
}
