use llmfit_core::{GpuBackend, SystemSpecs, hardware::GpuInfo};
use sysinfo::{CpuRefreshKind, MemoryRefreshKind, System};
use windows::{
    Win32::Graphics::Dxgi::{
        CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, DXGI_MEMORY_SEGMENT_GROUP_LOCAL,
        DXGI_MEMORY_SEGMENT_GROUP_NON_LOCAL, DXGI_QUERY_VIDEO_MEMORY_INFO, IDXGIAdapter1,
        IDXGIAdapter3, IDXGIFactory1,
    },
    core::Interface,
};

const GIB: f64 = 1_073_741_824.0;

pub(super) fn detect() -> SystemSpecs {
    let mut sys = System::new();
    sys.refresh_memory_specifics(MemoryRefreshKind::new().with_ram());
    sys.refresh_cpu_list(CpuRefreshKind::new());
    let mut gpus = Vec::new();
    // DXGI can be unavailable in a remote session. CPU fits still work there.
    if let Ok(factory) = unsafe { CreateDXGIFactory1::<IDXGIFactory1>() } {
        let mut index = 0;
        while let Ok(adapter) = unsafe { factory.EnumAdapters1(index) } {
            index += 1;
            if let Some(gpu) = gpu_info(&adapter) {
                gpus.push(gpu);
            }
        }
    }
    specs(&sys, gpus)
}

fn gpu_info(adapter: &IDXGIAdapter1) -> Option<GpuInfo> {
    let desc = unsafe { adapter.GetDesc1() }.ok()?;
    if desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0 {
        return None;
    }
    let adapter = adapter.cast::<IDXGIAdapter3>().ok();
    let memory = |segment| {
        let mut info = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
        // Node 0 is the adapter's primary node. DXGI writes one info structure.
        unsafe {
            adapter
                .as_ref()?
                .QueryVideoMemoryInfo(0, segment, &mut info)
        }
        .ok()?;
        Some(info)
    };
    // On UMA all memory is local; non-local memory has no budget.
    let unified_memory = desc.DedicatedVideoMemory == 0
        || memory(DXGI_MEMORY_SEGMENT_GROUP_NON_LOCAL).is_some_and(|m| m.Budget == 0);
    let bytes = if unified_memory {
        desc.SharedSystemMemory.max(desc.DedicatedVideoMemory)
    } else {
        desc.DedicatedVideoMemory
    };
    if bytes == 0 {
        return None;
    }
    let free_vram_gb = if unified_memory {
        None
    } else {
        memory(DXGI_MEMORY_SEGMENT_GROUP_LOCAL)
            .filter(|m| m.Budget > 0)
            .map(|m| m.Budget.saturating_sub(m.CurrentUsage).min(bytes as u64) as f64 / GIB)
    };
    let name = desc.Description.split(|&c| c == 0).next()?;
    Some(GpuInfo {
        name: String::from_utf16_lossy(name),
        vram_gb: Some(bytes as f64 / GIB),
        backend: match desc.VendorId {
            0x10de => GpuBackend::Cuda,
            0x8086 => GpuBackend::Sycl,
            _ => GpuBackend::Vulkan,
        },
        count: 1,
        unified_memory,
        free_vram_gb,
        free_vram_per_card_gb: free_vram_gb.into_iter().collect(),
        pcie_links: Vec::new(),
    })
}

fn specs(sys: &System, mut gpus: Vec<GpuInfo>) -> SystemSpecs {
    // Never add shared system RAM to discrete VRAM or count the shared pool twice.
    if gpus.iter().any(|g| !g.unified_memory) {
        gpus.retain(|g| !g.unified_memory);
    }
    let vram = |gpu: &GpuInfo| gpu.vram_gb.unwrap_or_default();
    gpus.sort_unstable_by(|a, b| vram(b).total_cmp(&vram(a)));
    let unified_memory = gpus.first().is_some_and(|g| g.unified_memory);
    if unified_memory {
        gpus.truncate(1);
    }
    let primary = gpus.first();
    let cpu_backend = if cfg!(target_arch = "aarch64") {
        GpuBackend::CpuArm
    } else {
        GpuBackend::CpuX86
    };
    SystemSpecs {
        total_ram_gb: sys.total_memory() as f64 / GIB,
        available_ram_gb: sys.available_memory() as f64 / GIB,
        total_cpu_cores: sys.cpus().len(),
        cpu_name: sys
            .cpus()
            .first()
            .map(|cpu| cpu.brand().to_owned())
            .unwrap_or_default(),
        has_gpu: primary.is_some(),
        gpu_vram_gb: primary.and_then(|g| g.vram_gb),
        total_gpu_vram_gb: primary.map(|_| gpus.iter().map(vram).sum()),
        gpu_available_gb: primary.and_then(|_| gpus.iter().map(|g| g.free_vram_gb).sum()),
        gpu_name: primary.map(|g| g.name.clone()),
        gpu_count: gpus.len() as u32,
        unified_memory,
        backend: primary.map_or(cpu_backend, |g| g.backend),
        gpus,
        cluster_mode: false,
        cluster_node_count: 0,
        cluster_node_gpu_counts: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hybrid_laptops_only_pool_discrete_memory() {
        let sys = System::new();
        let gpu = |gb, unified_memory| GpuInfo {
            name: format!("{gb} GB"),
            vram_gb: Some(gb),
            backend: GpuBackend::Vulkan,
            count: 1,
            unified_memory,
            free_vram_gb: None,
            free_vram_per_card_gb: Vec::new(),
            pcie_links: Vec::new(),
        };
        let mixed = specs(&sys, vec![gpu(32., true), gpu(4., false), gpu(8., false)]);
        assert_eq!(mixed.gpu_count, 2);
        assert_eq!(mixed.gpu_vram_gb, Some(8.));
        assert_eq!(mixed.total_gpu_vram_gb, Some(12.));
        assert_eq!(mixed.gpu_available_gb, None);

        let shared = specs(&sys, vec![gpu(8., true), gpu(8., true)]);
        assert!(shared.unified_memory);
        assert_eq!(shared.total_gpu_vram_gb, Some(8.));

        let cpu = specs(&sys, Vec::new());
        assert!(!cpu.has_gpu);
        assert_eq!(cpu.total_gpu_vram_gb, None);
        assert_eq!(cpu.gpu_available_gb, None);
    }
}
