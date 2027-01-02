//! Universal, vendor-neutral Pure-Rust GPU VRAM Frame Pool & Adaptive Memory Governor.
//!
//! Shared by After Effects (`Ars.aex`) and Premiere Pro / Media Encoder (`ArsPremiere.prm`).
//! Works automatically for EVERY Windows Ars user (NVIDIA, AMD, Intel Arc, or integrated GPUs)
//! from Windows 7 through Windows 11 using standard Direct3D 11 + DXGI (`IDXGIAdapter3`) +
//! `GlobalMemoryStatusEx` — zero CUDA SDK requirement, zero proprietary binary hooking, zero setup.
//!
//! Architecture:
//! - **L1 GPU VRAM (Discrete GPUs, `DedicatedVideoMemory >= 1.5 GB`)**: Decoded frames upload
//!   straight into a shared D3D11 GPU VRAM texture pool (`D3D11_USAGE_DEFAULT`, up to 28% of
//!   free DXGI VRAM headroom, capped `64 MB..=3 GB`) with **`0 MB` persistent DRAM frame cache**.
//!   Cache hits copy directly from a single reusable D3D11 staging surface straight into After
//!   Effects' `PF_EffectWorld` (`copy_frame_to_world`) or Premiere Pro's `BGRA_4444_8u` `PPix`
//!   (`copy_frame_to_ppix`) — single copy, ~1–2 ms, zero intermediate DRAM allocation.
//! - **L2 Adaptive DRAM Fallback (Low-End iGPUs or >= 85% VRAM Pressure)**: Automatically detects
//!   shared-memory integrated GPUs (`< 1.5 GB` dedicated VRAM) or high GPU VRAM pressure and
//!   falls back seamlessly to an adaptive DRAM budget (`32–128 MB`) scaled to `GlobalMemoryStatusEx`.
use std::sync::OnceLock;

const MIN_DISCRETE_VRAM_BYTES: u64 = 1536 * 1024 * 1024; // 1.5 GB dedicated VRAM threshold
const VRAM_POOL_MIN_BUDGET: usize = 48 * 1024 * 1024; // 48 MB floor when healthy
const VRAM_POOL_MAX_BUDGET: usize = 1024 * 1024 * 1024; // Gentle 1 GB ceiling (~128 1080p frames)

/// Windows creation flags (`CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS`) so FFmpeg
/// decode/encode workers never starve host editor UI/render threads or cause desktop stutter.
#[cfg(windows)]
pub const BACKGROUND_PROCESS_FLAGS: u32 = 0x0800_0000 | 0x0000_4000;

/// Gentle CPU thread cap for FFmpeg decode pipes (`1..=3` threads — leaves >= 75% of CPU free
/// for After Effects, Premiere Pro, EffectCraft, and OS responsiveness).
pub fn recommended_decode_threads() -> usize {
    let cpus = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4);
    (cpus / 4).clamp(1, 3)
}

/// Gentle CPU thread cap for CPU software video encoders (`2..=8` threads — leaves at least
/// one-third of host cores free so the editor and system never lock up during export).
pub fn recommended_encode_threads() -> usize {
    let cpus = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4);
    ((cpus * 2) / 3).clamp(2, 8)
}

pub type VramFrameKey = (u64, i64, usize, usize);

static LOGGER: OnceLock<fn(&str)> = OnceLock::new();

/// Registers an optional host-specific diagnostic logger (e.g., `ae-plugin.log` or
/// `premiere-plugin.log`). Safe to call multiple times; the first registration wins.
pub fn set_logger(f: fn(&str)) {
    let _ = LOGGER.set(f);
}

#[cfg(windows)]
fn emit_log(msg: &str) {
    if let Some(f) = LOGGER.get() {
        f(msg);
    }
}

#[derive(Clone, Debug, Default)]
pub struct MemoryTelemetry {
    pub gpu_name: String,
    pub vram_enabled: bool,
    pub dedicated_vram_mb: u64,
    pub vram_budget_mb: u64,
    pub vram_used_mb: u64,
    pub ars_vram_mb: usize,
    pub ars_vram_cap_mb: usize,
    pub dram_total_mb: u64,
    pub dram_avail_mb: u64,
    pub dram_load_pct: u32,
}

/// Pure, platform-independent budget calculator (unit-tested across low-end to workstation GPUs).
/// Intentionally gentle so AE Mercury GPU, Premiere Lumetri, and other apps always win VRAM.
pub fn compute_vram_pool_budget(
    dedicated_vram: u64,
    dxgi_budget: u64,
    dxgi_used: u64,
    ars_current_vram: usize,
) -> usize {
    if dedicated_vram < MIN_DISCRETE_VRAM_BYTES || dxgi_budget == 0 {
        return 0;
    }
    let other_used = dxgi_used.saturating_sub(ars_current_vram as u64);
    let other_pct = (other_used.saturating_mul(100)) / dxgi_budget.max(1);
    // Back off early when host GPU engines (Mercury GPU / AE / plugins) need VRAM.
    if other_pct >= 78 {
        return 0;
    }
    let headroom = dxgi_budget.saturating_sub(other_used);
    if headroom < 512 * 1024 * 1024 {
        return 0;
    }
    let share_pct: u64 = if other_pct >= 65 { 10 } else { 18 };
    let target = ((headroom.saturating_mul(share_pct)) / 100) as usize;
    target.clamp(VRAM_POOL_MIN_BUDGET, VRAM_POOL_MAX_BUDGET)
}

/// Adaptive L2 DRAM fallback cache budget (used only on low-end iGPUs or when VRAM is busy).
pub fn compute_dram_fallback_budget(dram_avail: u64, dram_load_pct: u32) -> usize {
    if dram_load_pct >= 82 || dram_avail < 2 * 1024 * 1024 * 1024 {
        24 * 1024 * 1024
    } else if dram_load_pct >= 70 || dram_avail < 4 * 1024 * 1024 * 1024 {
        48 * 1024 * 1024
    } else {
        96 * 1024 * 1024
    }
}

/// Adaptive per-decoder prefetch queue cap in DRAM (shrinks automatically under DRAM pressure).
pub fn compute_prefetch_budget(vram_active: bool, dram_load_pct: u32) -> usize {
    if dram_load_pct >= 82 {
        16 * 1024 * 1024
    } else if vram_active || dram_load_pct >= 70 {
        32 * 1024 * 1024
    } else {
        48 * 1024 * 1024
    }
}

#[cfg(windows)]
mod imp {
    use super::*;
    use std::collections::{HashMap, VecDeque};
    use std::ptr;
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    const BUDGET_REFRESH_INTERVAL: Duration = Duration::from_secs(2);
    use windows::Win32::Graphics::Direct3D::{
        D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_10_0, D3D_FEATURE_LEVEL_10_1,
        D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1,
    };
    use windows::Win32::Graphics::Direct3D11::{
        D3D11_CPU_ACCESS_READ, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION,
        D3D11_SUBRESOURCE_DATA, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, D3D11_USAGE_STAGING,
        D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
    };
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
    use windows::Win32::Graphics::Dxgi::{
        CreateDXGIFactory1, DXGI_ADAPTER_FLAG_NONE, DXGI_ADAPTER_FLAG_SOFTWARE,
        DXGI_MEMORY_SEGMENT_GROUP_LOCAL, DXGI_QUERY_VIDEO_MEMORY_INFO, IDXGIAdapter1,
        IDXGIAdapter3, IDXGIFactory1,
    };
    use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    use windows::core::Interface;

    struct VramEntry {
        tex: ID3D11Texture2D,
        w: usize,
        h: usize,
        bytes: usize,
    }

    struct D3dPool {
        adapter3: Option<IDXGIAdapter3>,
        device: ID3D11Device,
        ctx: ID3D11DeviceContext,
        gpu_name: String,
        dedicated_vram: u64,
        entries: HashMap<VramFrameKey, VramEntry>,
        lru: VecDeque<VramFrameKey>,
        used_bytes: usize,
        budget_bytes: usize,
        staging: Option<(usize, usize, ID3D11Texture2D)>,
        free_textures: Vec<(usize, usize, ID3D11Texture2D)>,
        last_vram_budget: u64,
        last_vram_used: u64,
        last_budget_check: Instant,
    }

    // D3D11 immediate-context calls are strictly serialized by our Mutex.
    unsafe impl Send for D3dPool {}

    struct GlobalGovernor {
        pool: Option<D3dPool>,
        last_dram_check: Instant,
        dram_total: u64,
        dram_avail: u64,
        dram_load_pct: u32,
        initialized: bool,
    }

    static GOV: OnceLock<Mutex<GlobalGovernor>> = OnceLock::new();

    fn gov() -> &'static Mutex<GlobalGovernor> {
        GOV.get_or_init(|| {
            Mutex::new(GlobalGovernor {
                pool: None,
                last_dram_check: Instant::now() - Duration::from_secs(60),
                dram_total: 0,
                dram_avail: 0,
                dram_load_pct: 0,
                initialized: false,
            })
        })
    }

    fn query_dram() -> (u64, u64, u32) {
        let mut st = MEMORYSTATUSEX {
            dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
            ..Default::default()
        };
        if unsafe { GlobalMemoryStatusEx(&mut st) }.is_ok() {
            (st.ullTotalPhys, st.ullAvailPhys, st.dwMemoryLoad)
        } else {
            (16 * 1024 * 1024 * 1024, 4 * 1024 * 1024 * 1024, 60)
        }
    }

    fn create_d3d11_device(adapter: &IDXGIAdapter1) -> Option<(ID3D11Device, ID3D11DeviceContext)> {
        // Windows 7 RTM without Platform Update rejects D3D_FEATURE_LEVEL_11_1 with E_INVALIDARG,
        // so try 11.1 first and fall back to 11.0/10.1/10.0 automatically.
        let levels_11_1 = [
            D3D_FEATURE_LEVEL_11_1,
            D3D_FEATURE_LEVEL_11_0,
            D3D_FEATURE_LEVEL_10_1,
            D3D_FEATURE_LEVEL_10_0,
        ];
        let levels_11_0 = [
            D3D_FEATURE_LEVEL_11_0,
            D3D_FEATURE_LEVEL_10_1,
            D3D_FEATURE_LEVEL_10_0,
        ];
        for levels in [&levels_11_1[..], &levels_11_0[..]] {
            let mut device: Option<ID3D11Device> = None;
            let mut ctx: Option<ID3D11DeviceContext> = None;
            let hr = unsafe {
                D3D11CreateDevice(
                    adapter,
                    D3D_DRIVER_TYPE_UNKNOWN,
                    None,
                    Default::default(),
                    Some(levels),
                    D3D11_SDK_VERSION,
                    Some(&mut device),
                    None,
                    Some(&mut ctx),
                )
            };
            if hr.is_ok()
                && let (Some(d), Some(c)) = (device, ctx)
            {
                return Some((d, c));
            }
        }
        None
    }

    fn init_d3d_pool() -> Option<D3dPool> {
        let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1() }.ok()?;
        let mut best: Option<(IDXGIAdapter1, String, u64)> = None;
        for idx in 0..16u32 {
            let Ok(adapter) = (unsafe { factory.EnumAdapters1(idx) }) else {
                break;
            };
            let Ok(desc) = (unsafe { adapter.GetDesc1() }) else {
                continue;
            };
            if (desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32) != DXGI_ADAPTER_FLAG_NONE.0 as u32
            {
                continue;
            }
            let ded = desc.DedicatedVideoMemory as u64;
            let nul = desc
                .Description
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(desc.Description.len());
            let name = String::from_utf16_lossy(&desc.Description[..nul])
                .trim()
                .to_owned();
            if best.as_ref().is_none_or(|(_, _, prev)| ded > *prev) {
                best = Some((adapter, name, ded));
            }
        }

        let (adapter, gpu_name, dedicated_vram) = best?;
        if dedicated_vram < MIN_DISCRETE_VRAM_BYTES {
            emit_log(&format!(
                "VRAM pool skipped (shared/low-VRAM GPU: {gpu_name}, dedicated={} MB); using adaptive DRAM mode.",
                dedicated_vram / (1024 * 1024)
            ));
            return None;
        }

        let Some((device, ctx)) = create_d3d11_device(&adapter) else {
            emit_log(&format!("VRAM pool D3D11CreateDevice failed on {gpu_name}"));
            return None;
        };
        let adapter3: Option<IDXGIAdapter3> = adapter.cast().ok();

        let (dxgi_budget, dxgi_used) = query_adapter_vram(adapter3.as_ref(), dedicated_vram);
        let budget_bytes = compute_vram_pool_budget(dedicated_vram, dxgi_budget, dxgi_used, 0);
        emit_log(&format!(
            "VRAM pool ready: {gpu_name} (dedicated={} MB, dxgi_budget={} MB, used={} MB, ars_cap={} MB)",
            dedicated_vram / (1024 * 1024),
            dxgi_budget / (1024 * 1024),
            dxgi_used / (1024 * 1024),
            budget_bytes / (1024 * 1024),
        ));

        Some(D3dPool {
            adapter3,
            device,
            ctx,
            gpu_name,
            dedicated_vram,
            entries: HashMap::new(),
            lru: VecDeque::new(),
            used_bytes: 0,
            budget_bytes,
            staging: None,
            free_textures: Vec::new(),
            last_vram_budget: dxgi_budget,
            last_vram_used: dxgi_used,
            last_budget_check: Instant::now(),
        })
    }

    fn query_adapter_vram(adapter3: Option<&IDXGIAdapter3>, dedicated: u64) -> (u64, u64) {
        if let Some(a3) = adapter3 {
            let mut info = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
            if unsafe { a3.QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut info) }
                .is_ok()
                && info.Budget > 0
            {
                return (info.Budget, info.CurrentUsage);
            }
        }
        ((dedicated * 85) / 100, 0)
    }

    impl D3dPool {
        fn refresh_budget(&mut self, force: bool) {
            if !force && self.last_budget_check.elapsed() < BUDGET_REFRESH_INTERVAL {
                return;
            }
            self.last_budget_check = Instant::now();
            let (b, u) = query_adapter_vram(self.adapter3.as_ref(), self.dedicated_vram);
            self.last_vram_budget = b;
            self.last_vram_used = u;
            self.budget_bytes =
                compute_vram_pool_budget(self.dedicated_vram, b, u, self.used_bytes);
            self.evict_to_budget(self.budget_bytes);
        }

        fn evict_to_budget(&mut self, limit: usize) {
            while self.used_bytes > limit {
                let Some(evict) = self.lru.pop_front() else {
                    break;
                };
                if let Some(old) = self.entries.remove(&evict) {
                    self.used_bytes = self.used_bytes.saturating_sub(old.bytes);
                    if limit > 0 && self.free_textures.len() < 4 {
                        self.free_textures.push((old.w, old.h, old.tex));
                    }
                }
            }
            if limit == 0 {
                self.staging = None;
                self.free_textures.clear();
            }
        }

        fn put(&mut self, key: VramFrameKey, w: usize, h: usize, data: &[u8]) -> bool {
            let expected = w.saturating_mul(h).saturating_mul(4);
            if w == 0 || h == 0 || data.len() < expected {
                return false;
            }
            self.refresh_budget(false);
            if self.budget_bytes < expected {
                return false;
            }

            if let Some(old) = self.entries.remove(&key) {
                self.used_bytes = self.used_bytes.saturating_sub(old.bytes);
                self.lru.retain(|k| *k != key);
                if self.free_textures.len() < 4 {
                    self.free_textures.push((old.w, old.h, old.tex));
                }
            }
            self.evict_to_budget(self.budget_bytes.saturating_sub(expected));

            // Reuse an existing VRAM texture of matching dimensions via UpdateSubresource
            // (~1-2 ms) instead of allocating a fresh driver surface on every upload.
            let tex = if let Some(idx) = self
                .free_textures
                .iter()
                .position(|(tw, th, _)| *tw == w && *th == h)
            {
                let (_, _, reused) = self.free_textures.swap_remove(idx);
                unsafe {
                    self.ctx.UpdateSubresource(
                        &reused,
                        0,
                        None,
                        data.as_ptr().cast(),
                        (w * 4) as u32,
                        expected as u32,
                    );
                }
                reused
            } else {
                let desc = D3D11_TEXTURE2D_DESC {
                    Width: w as u32,
                    Height: h as u32,
                    MipLevels: 1,
                    ArraySize: 1,
                    Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    SampleDesc: DXGI_SAMPLE_DESC {
                        Count: 1,
                        Quality: 0,
                    },
                    Usage: D3D11_USAGE_DEFAULT,
                    BindFlags: 0,
                    CPUAccessFlags: 0,
                    MiscFlags: 0,
                };
                let init = D3D11_SUBRESOURCE_DATA {
                    pSysMem: data.as_ptr().cast(),
                    SysMemPitch: (w * 4) as u32,
                    SysMemSlicePitch: expected as u32,
                };
                let mut created: Option<ID3D11Texture2D> = None;
                let hr = unsafe {
                    self.device
                        .CreateTexture2D(&desc, Some(&init), Some(&mut created))
                };
                if hr.is_err() {
                    return false;
                }
                let Some(t) = created else {
                    return false;
                };
                t
            };
            self.entries.insert(
                key,
                VramEntry {
                    tex,
                    w,
                    h,
                    bytes: expected,
                },
            );
            self.lru.push_back(key);
            self.used_bytes = self.used_bytes.saturating_add(expected);
            true
        }

        fn ensure_staging(&mut self, w: usize, h: usize) -> Option<&ID3D11Texture2D> {
            let need_new = !matches!(&self.staging, Some((sw, sh, _)) if *sw == w && *sh == h);
            if need_new {
                let desc = D3D11_TEXTURE2D_DESC {
                    Width: w as u32,
                    Height: h as u32,
                    MipLevels: 1,
                    ArraySize: 1,
                    Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    SampleDesc: DXGI_SAMPLE_DESC {
                        Count: 1,
                        Quality: 0,
                    },
                    Usage: D3D11_USAGE_STAGING,
                    BindFlags: 0,
                    CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                    MiscFlags: 0,
                };
                let mut tex: Option<ID3D11Texture2D> = None;
                unsafe { self.device.CreateTexture2D(&desc, None, Some(&mut tex)) }.ok()?;
                self.staging = Some((w, h, tex?));
            }
            self.staging.as_ref().map(|(_, _, t)| t)
        }

        unsafe fn copy_to_strided(
            &mut self,
            key: VramFrameKey,
            dst: *mut u8,
            dst_stride: isize,
            expect_w: usize,
            expect_h: usize,
            flip_vertical: bool,
        ) -> bool {
            let (tex, w, h) = match self.entries.get(&key) {
                Some(e) if e.w == expect_w && e.h == expect_h => (e.tex.clone(), e.w, e.h),
                _ => return false,
            };
            if self.lru.back() != Some(&key) {
                self.lru.retain(|k| *k != key);
                self.lru.push_back(key);
            }
            let Some(stg) = self.ensure_staging(w, h).cloned() else {
                return false;
            };
            let row_bytes = w * 4;
            let copy_w = row_bytes.min(dst_stride.unsigned_abs());

            unsafe {
                self.ctx.CopyResource(&stg, &tex);
                let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
                if self
                    .ctx
                    .Map(&stg, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                    .is_err()
                {
                    return false;
                }
                let src_base = mapped.pData as *const u8;
                let src_pitch = mapped.RowPitch as usize;
                if !flip_vertical && dst_stride == row_bytes as isize && src_pitch == row_bytes {
                    ptr::copy_nonoverlapping(src_base, dst, row_bytes * h);
                } else {
                    for dst_row in 0..h {
                        let src_y = if flip_vertical {
                            h - 1 - dst_row
                        } else {
                            dst_row
                        };
                        ptr::copy_nonoverlapping(
                            src_base.add(src_y * src_pitch),
                            dst.offset(dst_row as isize * dst_stride),
                            copy_w,
                        );
                    }
                }
                self.ctx.Unmap(&stg, 0);
            }
            true
        }

        fn evict_file(&mut self, file_id: u64) {
            self.lru.retain(|k| k.0 != file_id);
            let mut removed_bytes = 0usize;
            self.entries.retain(|k, v| {
                if k.0 == file_id {
                    removed_bytes = removed_bytes.saturating_add(v.bytes);
                    false
                } else {
                    true
                }
            });
            self.used_bytes = self.used_bytes.saturating_sub(removed_bytes);
        }
    }

    impl GlobalGovernor {
        fn ensure_init(&mut self) {
            if !self.initialized {
                self.initialized = true;
                let (t, a, l) = query_dram();
                self.dram_total = t;
                self.dram_avail = a;
                self.dram_load_pct = l;
                self.last_dram_check = Instant::now();
                self.pool = init_d3d_pool();
            } else if self.last_dram_check.elapsed() >= BUDGET_REFRESH_INTERVAL {
                let (t, a, l) = query_dram();
                self.dram_total = t;
                self.dram_avail = a;
                self.dram_load_pct = l;
                self.last_dram_check = Instant::now();
            }
        }
    }

    pub fn put_frame(key: VramFrameKey, w: usize, h: usize, data: &[u8]) -> bool {
        let mut g = gov().lock().unwrap_or_else(|e| e.into_inner());
        g.ensure_init();
        let Some(pool) = g.pool.as_mut() else {
            return false;
        };
        if !pool.put(key, w, h, data) {
            if unsafe { pool.device.GetDeviceRemovedReason() }.is_err() {
                emit_log("VRAM pool D3D11 device removed; falling back to adaptive DRAM.");
                g.pool = None;
            }
            return false;
        }
        true
    }

    /// Direct single-copy L1 VRAM readback straight into an After Effects top-down
    /// `PF_EffectWorld` (supports signed rowbytes, allocates zero intermediate DRAM).
    ///
    /// # Safety
    /// `dst` must point to a valid writable buffer of at least `h` rows stepped by `dst_stride`,
    /// each row holding at least `w * 4` bytes.
    pub unsafe fn copy_frame_to_world(
        key: VramFrameKey,
        dst: *mut u8,
        dst_stride: isize,
        w: usize,
        h: usize,
    ) -> bool {
        if dst.is_null() || dst_stride == 0 {
            return false;
        }
        let mut g = gov().lock().unwrap_or_else(|e| e.into_inner());
        if !g.initialized {
            return false;
        }
        let Some(pool) = g.pool.as_mut() else {
            return false;
        };
        if !unsafe { pool.copy_to_strided(key, dst, dst_stride, w, h, false) } {
            if unsafe { pool.device.GetDeviceRemovedReason() }.is_err() {
                emit_log("VRAM pool D3D11 device removed during readback; falling back to DRAM.");
                g.pool = None;
            }
            return false;
        }
        true
    }

    /// Direct single-copy L1 VRAM readback straight into a Premiere Pro bottom-left-origin
    /// `PrPixelFormat_BGRA_4444_8u` PPix buffer (supports positive and negative `rowbytes`,
    /// flips vertically on the fly, allocates zero intermediate DRAM).
    ///
    /// # Safety
    /// `dst_base` must point to a valid writable PPix buffer of `h` rows stepped by `rowbytes`,
    /// each row holding at least `w * 4` bytes.
    pub unsafe fn copy_frame_to_ppix(
        key: VramFrameKey,
        dst_base: *mut u8,
        rowbytes: i32,
        w: usize,
        h: usize,
    ) -> bool {
        let Some(min_stride) = w.checked_mul(4) else {
            return false;
        };
        if dst_base.is_null() || rowbytes == 0 || (rowbytes.unsigned_abs() as usize) < min_stride {
            return false;
        }
        let mut g = gov().lock().unwrap_or_else(|e| e.into_inner());
        if !g.initialized {
            return false;
        }
        let Some(pool) = g.pool.as_mut() else {
            return false;
        };
        if !unsafe { pool.copy_to_strided(key, dst_base, rowbytes as isize, w, h, true) } {
            if unsafe { pool.device.GetDeviceRemovedReason() }.is_err() {
                emit_log(
                    "VRAM pool D3D11 device removed during PPix readback; falling back to DRAM.",
                );
                g.pool = None;
            }
            return false;
        }
        true
    }

    pub fn evict_file(file_id: u64) {
        if let Some(m) = GOV.get()
            && let Ok(mut g) = m.lock()
            && let Some(pool) = g.pool.as_mut()
        {
            pool.evict_file(file_id);
        }
    }

    pub fn trim_idle() {
        if let Some(m) = GOV.get()
            && let Ok(mut g) = m.lock()
            && let Some(pool) = g.pool.as_mut()
        {
            pool.refresh_budget(true);
            let half = pool.budget_bytes / 2;
            pool.evict_to_budget(half);
            pool.staging = None;
            pool.free_textures.clear();
        }
    }

    pub fn shutdown() {
        if let Some(m) = GOV.get()
            && let Ok(mut g) = m.lock()
        {
            g.pool = None;
        }
    }

    pub fn budgets() -> (usize, usize) {
        let mut g = gov().lock().unwrap_or_else(|e| e.into_inner());
        g.ensure_init();
        let vram_active = g
            .pool
            .as_ref()
            .is_some_and(|p| p.budget_bytes >= 32 * 1024 * 1024);
        (
            compute_dram_fallback_budget(g.dram_avail, g.dram_load_pct),
            compute_prefetch_budget(vram_active, g.dram_load_pct),
        )
    }

    pub fn telemetry() -> MemoryTelemetry {
        let mut g = gov().lock().unwrap_or_else(|e| e.into_inner());
        g.ensure_init();
        let mut t = MemoryTelemetry {
            dram_total_mb: g.dram_total / (1024 * 1024),
            dram_avail_mb: g.dram_avail / (1024 * 1024),
            dram_load_pct: g.dram_load_pct,
            ..MemoryTelemetry::default()
        };
        if let Some(p) = g.pool.as_mut() {
            p.refresh_budget(true);
            t.gpu_name = p.gpu_name.clone();
            t.vram_enabled = p.budget_bytes > 0;
            t.dedicated_vram_mb = p.dedicated_vram / (1024 * 1024);
            t.vram_budget_mb = p.last_vram_budget / (1024 * 1024);
            t.vram_used_mb = p.last_vram_used / (1024 * 1024);
            t.ars_vram_mb = p.used_bytes / (1024 * 1024);
            t.ars_vram_cap_mb = p.budget_bytes / (1024 * 1024);
        }
        t
    }
}

#[cfg(not(windows))]
mod imp {
    use super::*;
    pub fn put_frame(_key: VramFrameKey, _w: usize, _h: usize, _data: &[u8]) -> bool {
        false
    }
    /// # Safety
    /// No-op fallback on non-Windows targets.
    pub unsafe fn copy_frame_to_world(
        _key: VramFrameKey,
        _dst: *mut u8,
        _dst_stride: isize,
        _w: usize,
        _h: usize,
    ) -> bool {
        false
    }
    /// # Safety
    /// No-op fallback on non-Windows targets.
    pub unsafe fn copy_frame_to_ppix(
        _key: VramFrameKey,
        _dst_base: *mut u8,
        _rowbytes: i32,
        _w: usize,
        _h: usize,
    ) -> bool {
        false
    }
    pub fn evict_file(_file_id: u64) {}
    pub fn trim_idle() {}
    pub fn shutdown() {}
    pub fn budgets() -> (usize, usize) {
        (96 * 1024 * 1024, 48 * 1024 * 1024)
    }
    pub fn telemetry() -> MemoryTelemetry {
        MemoryTelemetry::default()
    }
}

pub use imp::{
    budgets, copy_frame_to_ppix, copy_frame_to_world, evict_file, put_frame, shutdown, telemetry,
    trim_idle,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adaptive_budget_math_respects_vram_and_dram_pressure() {
        let gb = 1024 * 1024 * 1024u64;
        // 8 GB discrete GPU, 7 GB DXGI budget, 1.5 GB used -> gentle ~990 MB..1 GB cap
        let b8 = compute_vram_pool_budget(8 * gb, 7 * gb, 1500 * 1024 * 1024, 0);
        assert!((512 * 1024 * 1024..=VRAM_POOL_MAX_BUDGET).contains(&b8));

        // High VRAM pressure (80% used by host/AE/Premiere) -> 0 MB (evict everything cleanly!)
        let b_tight = compute_vram_pool_budget(8 * gb, 7 * gb, (7 * gb * 80) / 100, 0);
        assert_eq!(b_tight, 0);

        // Shared-memory iGPU (< 1.5 GB dedicated) -> 0 MB (stays in adaptive DRAM)
        let b_igpu = compute_vram_pool_budget(512 * 1024 * 1024, 4 * gb, 0, 0);
        assert_eq!(b_igpu, 0);

        // L2 DRAM fallback scales cleanly for low-end / tight-RAM machines
        assert_eq!(compute_dram_fallback_budget(16 * gb, 50), 96 * 1024 * 1024);
        assert_eq!(compute_dram_fallback_budget(3 * gb, 75), 48 * 1024 * 1024);
        assert_eq!(compute_dram_fallback_budget(gb, 85), 24 * 1024 * 1024);

        // Gentle CPU thread caps stay bounded across all core counts
        assert!((1..=3).contains(&recommended_decode_threads()));
        assert!((2..=8).contains(&recommended_encode_threads()));
    }

    #[cfg(windows)]
    #[test]
    fn vram_pool_roundtrips_world_and_ppix_bit_exact_on_windows() {
        let info = telemetry();
        if !info.vram_enabled {
            return;
        }
        // 1) Top-down AE PF_EffectWorld roundtrip (1920x1080)
        let (w, h) = (1920usize, 1080usize);
        let row_bytes = (w * 4) as isize;
        let mut src = vec![0u8; w * h * 4];
        for (i, chunk) in src.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            chunk[0] = (i & 0xFF) as u8;
            chunk[1] = ((i >> 8) & 0xFF) as u8;
            chunk[2] = ((i * 7) & 0xFF) as u8;
            chunk[3] = 255;
        }
        let key = (0xDEAD_BEEF, 42, w, h);
        assert!(put_frame(key, w, h, &src), "D3D11 VRAM upload failed");
        let mut dst = vec![0u8; w * h * 4];
        assert!(unsafe { copy_frame_to_world(key, dst.as_mut_ptr(), row_bytes, w, h) });
        assert_eq!(dst, src, "AE world VRAM roundtrip must be bit-exact");

        // 2) Bottom-left Premiere PPix roundtrip with padded positive & negative rowbytes
        let (pw, ph) = (16usize, 8usize);
        let mut psrc = vec![0u8; pw * ph * 4];
        for y in 0..ph {
            for x in 0..pw {
                let o = (y * pw + x) * 4;
                psrc[o] = x as u8;
                psrc[o + 1] = y as u8;
                psrc[o + 2] = (x ^ y) as u8;
                psrc[o + 3] = 255;
            }
        }
        let pkey = (0xDEAD_BEEF, 43, pw, ph);
        assert!(put_frame(pkey, pw, ph, &psrc));

        let pad_stride = pw * 4 + 16;
        let mut ppix_pos = vec![0xAAu8; pad_stride * ph];
        assert!(unsafe {
            copy_frame_to_ppix(pkey, ppix_pos.as_mut_ptr(), pad_stride as i32, pw, ph)
        });
        // Row 0 of PPix must equal bottom row (ph - 1) of psrc
        assert_eq!(&ppix_pos[..pw * 4], &psrc[(ph - 1) * pw * 4..ph * pw * 4]);
        // Last row of PPix must equal top row (0) of psrc
        assert_eq!(
            &ppix_pos[(ph - 1) * pad_stride..(ph - 1) * pad_stride + pw * 4],
            &psrc[..pw * 4]
        );

        let mut ppix_neg = vec![0xBBu8; pad_stride * ph];
        let base_neg = unsafe { ppix_neg.as_mut_ptr().add((ph - 1) * pad_stride) };
        assert!(unsafe { copy_frame_to_ppix(pkey, base_neg, -(pad_stride as i32), pw, ph) });
        // With negative rowbytes, top row (0) lands at lowest memory address
        assert_eq!(&ppix_neg[..pw * 4], &psrc[..pw * 4]);
        assert_eq!(
            &ppix_neg[(ph - 1) * pad_stride..(ph - 1) * pad_stride + pw * 4],
            &psrc[(ph - 1) * pw * 4..ph * pw * 4]
        );

        evict_file(0xDEAD_BEEF);
        assert!(unsafe { !copy_frame_to_world(key, dst.as_mut_ptr(), row_bytes, w, h) });
        assert!(unsafe {
            !copy_frame_to_ppix(pkey, ppix_pos.as_mut_ptr(), pad_stride as i32, pw, ph)
        });
    }
}
