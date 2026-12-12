//! DXGI Desktop Duplication screen capture backend (multi-monitor, persistent cache & HDR aware).

use std::cell::RefCell;
use std::mem::size_of;
use std::ptr;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows::core::Interface;
use windows::Win32::Devices::Display::{
    DisplayConfigGetDeviceInfo, GetDisplayConfigBufferSizes, QueryDisplayConfig,
    DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL, DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
    DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_PATH_INFO, DISPLAYCONFIG_SDR_WHITE_LEVEL,
    DISPLAYCONFIG_SOURCE_DEVICE_NAME, QDC_ONLY_ACTIVE_PATHS,
};
use windows::Win32::Foundation::ERROR_SUCCESS;
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
    D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAPPED_SUBRESOURCE,
    D3D11_MAP_READ, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_B8G8R8A8_UNORM_SRGB,
    DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_FORMAT_UNKNOWN, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, IDXGIAdapter, IDXGIAdapter1, IDXGIFactory1, IDXGIOutput, IDXGIOutput1,
    IDXGIOutput5, IDXGIOutputDuplication, IDXGIResource, DXGI_ERROR_NOT_FOUND,
    DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO,
};

use crate::types::{CapturedImage, RectI};

const COLD_MAX_ACQUIRE_DURATION: Duration = Duration::from_millis(100);
const COLD_PER_ATTEMPT_TIMEOUT_MS: u32 = 25;
const WARM_SETTLE_TIMEOUT_MS: u32 = 15;
const WARM_MAX_ZERO_MS_DRAINS: usize = 4;

/// Preferred formats for `IDXGIOutput5::DuplicateOutput1`:
/// standard SDR BGRA8 and HDR/WCG scRGB 16-bit float RGBA.
const SUPPORTED_DUPLICATION_FORMATS: [DXGI_FORMAT; 2] = [
    DXGI_FORMAT_B8G8R8A8_UNORM,
    DXGI_FORMAT_R16G16B16A16_FLOAT,
];

/// Default Windows HDR SDR content white level (`2500` == 2.5x * 80 nits = 200 nits)
/// used when `DisplayConfigGetDeviceInfo(GET_SDR_WHITE_LEVEL)` is unavailable.
const DEFAULT_SDR_WHITE_LEVEL: u32 = 2500;
const DEFAULT_SDR_WHITE_SCALE: f32 = 2.5;
/// Linear normalized knee below which SDR content is preserved 1:1 with zero distortion.
/// Above `HDR_SOFT_KNEE`, a C1-continuous soft-shoulder rolloff compresses SDR white
/// (`n = 1.0`) to clean non-clipped white (~250/255) and HDR highlights (`n = 2.0..8.0`)
/// smoothly into `253..255`.
const HDR_SOFT_KNEE: f32 = 0.92;
const HDR_SOFT_HEADROOM: f32 = 1.0 - HDR_SOFT_KNEE;
/// Refresh interval for re-querying per-monitor Windows HDR SDR white levels so live
/// changes to the Windows "SDR content brightness" slider take effect without restarting.
const SDR_WHITE_REFRESH_INTERVAL: Duration = Duration::from_secs(2);
const HDR_LUT_CACHE_LIMIT: usize = 16;

struct CachedOutput {
    duplication: IDXGIOutputDuplication,
    device_name: [u16; 32],
    bounds: RectI,
    staging: Option<ID3D11Texture2D>,
    format: DXGI_FORMAT,
    has_valid_frame: bool,
    sdr_white_level: u32,
    sdr_white_queried_at: Instant,
}

struct CachedAdapter {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    outputs: Vec<CachedOutput>,
}

struct DxgiSession {
    factory: IDXGIFactory1,
    adapters: Vec<CachedAdapter>,
    origin_x: i32,
    origin_y: i32,
    width: u32,
    height: u32,
}

// Jietu invokes `capture_virtual_screen()` from the main STA UI thread, so a
// thread-local cache avoids mutex overhead and respects COM STA thread affinity.
thread_local! {
    static DXGI_SESSION: RefCell<Option<DxgiSession>> = const { RefCell::new(None) };
}

struct FrameReleaseGuard<'a>(&'a IDXGIOutputDuplication);

impl Drop for FrameReleaseGuard<'_> {
    fn drop(&mut self) {
        unsafe {
            let _ = self.0.ReleaseFrame();
        }
    }
}

struct TextureUnmapGuard<'a> {
    context: &'a ID3D11DeviceContext,
    texture: &'a ID3D11Texture2D,
}

impl Drop for TextureUnmapGuard<'_> {
    fn drop(&mut self) {
        unsafe {
            self.context.Unmap(self.texture, 0);
        }
    }
}

/// Captures the unified virtual desktop across all desktop-attached DXGI outputs.
///
/// Keeps a thread-local persistent DXGI session (factory, D3D11 devices, output
/// duplications, and reusable staging textures) across captures for sub-millisecond
/// warm acquisitions. Automatically invalidates and rebuilds once on monitor
/// hotplug/mode change or `DXGI_ERROR_ACCESS_LOST`.
///
/// Returns `Err(...)` cleanly on unsupported environments (e.g., RDP, headless,
/// unsupported pixel format, or unrecoverable device loss) so callers can fall
/// back to GDI.
pub fn capture_dxgi() -> Result<CapturedImage, String> {
    DXGI_SESSION.with(|cell| {
        let mut slot = cell.borrow_mut();

        let mut reused_cached = false;
        if let Some(session) = slot.as_ref() {
            if unsafe { session.factory.IsCurrent() }.as_bool() {
                reused_cached = true;
            } else {
                // Display topology or mode changed; drop old COM interfaces before rebuilding.
                *slot = None;
            }
        }

        if !reused_cached {
            *slot = Some(build_session()?);
        }

        let first_attempt = match slot.as_mut() {
            Some(session) => capture_with_session(session),
            None => unreachable!("session is always initialized above"),
        };

        match first_attempt {
            Ok(image) => Ok(image),
            Err(first_err) if reused_cached => {
                // Cached session became invalid (e.g. DXGI_ERROR_ACCESS_LOST,
                // GPU reset, or mode change mid-capture). Drop old resources first,
                // rebuild once cleanly, and retry.
                *slot = None;
                let mut fresh = build_session().map_err(|rebuild_err| {
                    format!("{first_err}; DXGI session rebuild failed: {rebuild_err}")
                })?;
                match capture_with_session(&mut fresh) {
                    Ok(image) => {
                        *slot = Some(fresh);
                        Ok(image)
                    }
                    Err(retry_err) => {
                        Err(format!("{first_err}; DXGI retry failed: {retry_err}"))
                    }
                }
            }
            Err(err) => {
                *slot = None;
                Err(err)
            }
        }
    })
}

/// Captures a specific screen region (in virtual desktop coordinates) via the cached
/// DXGI Desktop Duplication session and crops cleanly to `region`.
pub fn capture_region_dxgi(region: RectI) -> Result<CapturedImage, String> {
    let r = region.normalized();
    if r.is_empty() {
        return Err(format!(
            "cannot capture empty region: {}x{}",
            r.width(),
            r.height()
        ));
    }

    let full = capture_dxgi()?;
    let local = RectI::new(
        r.left.saturating_sub(full.origin_x),
        r.top.saturating_sub(full.origin_y),
        r.right.saturating_sub(full.origin_x),
        r.bottom.saturating_sub(full.origin_y),
    );
    let cropped = full
        .crop(local)
        .ok_or_else(|| "requested region lies outside DXGI virtual desktop".to_string())?;
    if cropped.width != r.width() as u32 || cropped.height != r.height() as u32 {
        return Err(format!(
            "DXGI cropped dimensions ({}x{}) did not match requested region ({}x{})",
            cropped.width,
            cropped.height,
            r.width(),
            r.height()
        ));
    }
    Ok(cropped)
}

fn utf16_z_slice(buf: &[u16]) -> &[u16] {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    &buf[..end]
}

/// Queries the Windows Display Configuration API for every active monitor's
/// `(GDI DeviceName, SDRWhiteLevel)` where `1000` == 80 nits.
fn query_all_sdr_white_levels() -> Vec<(Vec<u16>, u32)> {
    let mut num_paths = 0u32;
    let mut num_modes = 0u32;
    let size_err = unsafe {
        GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut num_paths, &mut num_modes)
    };
    if size_err != ERROR_SUCCESS || num_paths == 0 {
        return Vec::new();
    }

    let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); num_paths as usize];
    let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); num_modes as usize];
    let query_err = unsafe {
        QueryDisplayConfig(
            QDC_ONLY_ACTIVE_PATHS,
            &mut num_paths,
            paths.as_mut_ptr(),
            &mut num_modes,
            modes.as_mut_ptr(),
            None,
        )
    };
    if query_err != ERROR_SUCCESS {
        return Vec::new();
    }

    let mut results = Vec::with_capacity(num_paths as usize);
    for path in &paths[..num_paths as usize] {
        let mut source_name = DISPLAYCONFIG_SOURCE_DEVICE_NAME::default();
        source_name.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME;
        source_name.header.size = size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32;
        source_name.header.adapterId = path.sourceInfo.adapterId;
        source_name.header.id = path.sourceInfo.id;

        if unsafe { DisplayConfigGetDeviceInfo(&mut source_name.header) } != 0 {
            continue;
        }

        let mut sdr_white = DISPLAYCONFIG_SDR_WHITE_LEVEL::default();
        sdr_white.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL;
        sdr_white.header.size = size_of::<DISPLAYCONFIG_SDR_WHITE_LEVEL>() as u32;
        sdr_white.header.adapterId = path.targetInfo.adapterId;
        sdr_white.header.id = path.targetInfo.id;

        if unsafe { DisplayConfigGetDeviceInfo(&mut sdr_white.header) } != 0 {
            continue;
        }
        if sdr_white.SDRWhiteLevel == 0 {
            continue;
        }

        let name = utf16_z_slice(&source_name.viewGdiDeviceName).to_vec();
        if !name.is_empty() {
            results.push((name, sdr_white.SDRWhiteLevel));
        }
    }

    results
}

fn lookup_sdr_white_level(table: &[(Vec<u16>, u32)], device_name: &[u16; 32]) -> u32 {
    let target = utf16_z_slice(device_name);
    table
        .iter()
        .find(|(name, _)| name.as_slice() == target)
        .map(|(_, level)| *level)
        .unwrap_or(DEFAULT_SDR_WHITE_LEVEL)
}

/// Converts Windows `DISPLAYCONFIG_SDR_WHITE_LEVEL.SDRWhiteLevel` (`1000` == 80 nits)
/// into the linear scRGB SDR white scale factor clamped to `[1.0, 6.0]`.
#[inline]
pub(crate) fn sdr_white_level_to_scale(sdr_white_level: u32) -> f32 {
    if sdr_white_level == 0 {
        return DEFAULT_SDR_WHITE_SCALE;
    }
    (sdr_white_level as f32 / 1000.0).clamp(1.0, 6.0)
}

fn build_session() -> Result<DxgiSession, String> {
    let factory: IDXGIFactory1 =
        unsafe { CreateDXGIFactory1() }.map_err(|e| format!("CreateDXGIFactory1 failed: {e}"))?;
    let sdr_table = query_all_sdr_white_levels();
    let queried_at = Instant::now();

    let mut adapters: Vec<CachedAdapter> = Vec::new();
    let mut min_left = i32::MAX;
    let mut min_top = i32::MAX;
    let mut max_right = i32::MIN;
    let mut max_bottom = i32::MIN;

    let mut adapter_idx = 0u32;
    loop {
        let adapter = match unsafe { factory.EnumAdapters1(adapter_idx) } {
            Ok(a) => a,
            Err(e) if e.code() == DXGI_ERROR_NOT_FOUND => break,
            Err(e) => return Err(format!("EnumAdapters1({adapter_idx}) failed: {e}")),
        };
        adapter_idx += 1;

        let mut attached_outputs: Vec<(IDXGIOutput, [u16; 32], RectI)> = Vec::new();
        let mut output_idx = 0u32;
        loop {
            let output = match unsafe { adapter.EnumOutputs(output_idx) } {
                Ok(o) => o,
                Err(e) if e.code() == DXGI_ERROR_NOT_FOUND => break,
                Err(e) => {
                    return Err(format!(
                        "EnumOutputs(adapter={adapter_idx}, output={output_idx}) failed: {e}"
                    ));
                }
            };
            output_idx += 1;

            let desc = match unsafe { output.GetDesc() } {
                Ok(d) => d,
                Err(_) => continue,
            };
            if !desc.AttachedToDesktop.as_bool() {
                continue;
            }
            let r = desc.DesktopCoordinates;
            let bounds = RectI::new(r.left, r.top, r.right, r.bottom);
            if bounds.is_empty() {
                continue;
            }

            min_left = min_left.min(bounds.left);
            min_top = min_top.min(bounds.top);
            max_right = max_right.max(bounds.right);
            max_bottom = max_bottom.max(bounds.bottom);
            attached_outputs.push((output, desc.DeviceName, bounds));
        }

        if attached_outputs.is_empty() {
            continue;
        }

        let (device, context) = create_d3d11_device(&adapter)?;
        let mut cached_outputs = Vec::with_capacity(attached_outputs.len());
        for (output, device_name, bounds) in attached_outputs {
            let duplication = create_duplication(&output, &device)?;
            let sdr_white_level = lookup_sdr_white_level(&sdr_table, &device_name);
            cached_outputs.push(CachedOutput {
                duplication,
                device_name,
                bounds,
                staging: None,
                format: DXGI_FORMAT_UNKNOWN,
                has_valid_frame: false,
                sdr_white_level,
                sdr_white_queried_at: queried_at,
            });
        }

        adapters.push(CachedAdapter {
            device,
            context,
            outputs: cached_outputs,
        });
    }

    if adapters.is_empty() || max_right <= min_left || max_bottom <= min_top {
        return Err("no desktop-attached DXGI outputs found".to_string());
    }

    let width = (max_right - min_left) as u32;
    let height = (max_bottom - min_top) as u32;

    Ok(DxgiSession {
        factory,
        adapters,
        origin_x: min_left,
        origin_y: min_top,
        width,
        height,
    })
}

fn create_d3d11_device(
    adapter: &IDXGIAdapter1,
) -> Result<(ID3D11Device, ID3D11DeviceContext), String> {
    let base_adapter: IDXGIAdapter = adapter
        .cast()
        .map_err(|e| format!("cast IDXGIAdapter1 -> IDXGIAdapter failed: {e}"))?;

    let feature_levels = [D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0];
    let mut device: Option<ID3D11Device> = None;
    let mut context: Option<ID3D11DeviceContext> = None;

    unsafe {
        D3D11CreateDevice(
            &base_adapter,
            D3D_DRIVER_TYPE_UNKNOWN,
            None,
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            Some(&feature_levels),
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut context),
        )
    }
    .map_err(|e| format!("D3D11CreateDevice failed: {e}"))?;

    let device = device.ok_or_else(|| "D3D11CreateDevice returned null device".to_string())?;
    let context = context.ok_or_else(|| "D3D11CreateDevice returned null context".to_string())?;
    Ok((device, context))
}

/// Creates a desktop duplication interface, preferring `IDXGIOutput5::DuplicateOutput1`
/// (which supports HDR/10-bit `R16G16B16A16_FLOAT` alongside `B8G8R8A8_UNORM`) and
/// falling back to `IDXGIOutput1::DuplicateOutput` on older systems/drivers.
fn create_duplication(
    output: &IDXGIOutput,
    device: &ID3D11Device,
) -> Result<IDXGIOutputDuplication, String> {
    if let Ok(output5) = output.cast::<IDXGIOutput5>() {
        if let Ok(duplication) =
            unsafe { output5.DuplicateOutput1(device, 0, &SUPPORTED_DUPLICATION_FORMATS) }
        {
            return Ok(duplication);
        }
    }

    let output1: IDXGIOutput1 = output
        .cast()
        .map_err(|e| format!("cast IDXGIOutput -> IDXGIOutput1 failed: {e}"))?;

    unsafe { output1.DuplicateOutput(device) }
        .map_err(|e| format!("IDXGIOutput1::DuplicateOutput failed: {e}"))
}

fn capture_with_session(session: &mut DxgiSession) -> Result<CapturedImage, String> {
    let dst_stride = (session.width as usize)
        .checked_mul(4)
        .ok_or_else(|| "DXGI virtual screen stride overflow".to_string())?;
    let total_bytes = dst_stride
        .checked_mul(session.height as usize)
        .ok_or_else(|| "DXGI virtual screen buffer size overflow".to_string())?;

    // Initialize dead space between monitors to opaque black (B=0, G=0, R=0, A=255).
    let mut bgra = vec![0u8; total_bytes];
    for px in bgra.as_chunks_mut::<4>().0 {
        px[3] = 0xFF;
    }

    // Refresh per-monitor SDR white levels periodically when any cached output is HDR
    // so live adjustments to Windows' "SDR content brightness" slider take effect.
    let needs_sdr_refresh = session.adapters.iter().any(|adapter| {
        adapter.outputs.iter().any(|o| {
            o.format == DXGI_FORMAT_R16G16B16A16_FLOAT
                && o.sdr_white_queried_at.elapsed() >= SDR_WHITE_REFRESH_INTERVAL
        })
    });
    if needs_sdr_refresh {
        let sdr_table = query_all_sdr_white_levels();
        let now = Instant::now();
        for adapter in &mut session.adapters {
            for output in &mut adapter.outputs {
                output.sdr_white_level = lookup_sdr_white_level(&sdr_table, &output.device_name);
                output.sdr_white_queried_at = now;
            }
        }
    }

    for adapter in &mut session.adapters {
        for output in &mut adapter.outputs {
            capture_cached_output(
                &adapter.device,
                &adapter.context,
                output,
                session.origin_x,
                session.origin_y,
                session.width,
                session.height,
                &mut bgra,
            )?;
        }
    }

    Ok(CapturedImage {
        origin_x: session.origin_x,
        origin_y: session.origin_y,
        width: session.width,
        height: session.height,
        bgra,
    })
}

fn is_supported_format(format: DXGI_FORMAT) -> bool {
    matches!(
        format,
        DXGI_FORMAT_B8G8R8A8_UNORM
            | DXGI_FORMAT_B8G8R8A8_UNORM_SRGB
            | DXGI_FORMAT_R16G16B16A16_FLOAT
    )
}

#[allow(clippy::too_many_arguments)]
fn capture_cached_output(
    device: &ID3D11Device,
    context: &ID3D11DeviceContext,
    output: &mut CachedOutput,
    origin_x: i32,
    origin_y: i32,
    dst_width: u32,
    dst_height: u32,
    dst_bgra: &mut [u8],
) -> Result<(), String> {
    if output.has_valid_frame && output.staging.is_some() {
        return capture_warm_output(
            device, context, output, origin_x, origin_y, dst_width, dst_height, dst_bgra,
        );
    }

    capture_cold_output(
        device, context, output, origin_x, origin_y, dst_width, dst_height, dst_bgra,
    )
}

/// Fast path when we already have a populated staging texture from a previous capture.
#[allow(clippy::too_many_arguments)]
fn capture_warm_output(
    device: &ID3D11Device,
    context: &ID3D11DeviceContext,
    output: &mut CachedOutput,
    origin_x: i32,
    origin_y: i32,
    dst_width: u32,
    dst_height: u32,
    dst_bgra: &mut [u8],
) -> Result<(), String> {
    let mut got_fresh_frame = false;

    // Step 1: Try non-blocking 0ms acquisition first to pick up any pending desktop update immediately.
    for _ in 0..WARM_MAX_ZERO_MS_DRAINS {
        let mut frame_info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut desktop_resource = None;
        let res = unsafe {
            output
                .duplication
                .AcquireNextFrame(0, &mut frame_info, &mut desktop_resource)
        };

        match res {
            Ok(()) => {
                let _frame_guard = FrameReleaseGuard(&output.duplication);
                if frame_info.LastPresentTime != 0 || frame_info.AccumulatedFrames > 0 {
                    copy_frame_to_staging(
                        device,
                        context,
                        output.bounds,
                        &mut output.staging,
                        &mut output.format,
                        desktop_resource,
                    )?;
                    got_fresh_frame = true;
                    break;
                }
                // Pointer-only metadata update; continue draining in case a real present is queued.
            }
            Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => break,
            Err(e) => return Err(format!("DXGI AcquireNextFrame failed: {e}")),
        }
    }

    // Step 2: If no new desktop frame was ready at 0ms, wait up to a short 15ms window
    // in case a desktop update was mid-present right before capture. If it still times out
    // because the desktop is static, reuse the cached staging texture cleanly.
    if !got_fresh_frame {
        let mut frame_info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut desktop_resource = None;
        let res = unsafe {
            output.duplication.AcquireNextFrame(
                WARM_SETTLE_TIMEOUT_MS,
                &mut frame_info,
                &mut desktop_resource,
            )
        };

        match res {
            Ok(()) => {
                let _frame_guard = FrameReleaseGuard(&output.duplication);
                if frame_info.LastPresentTime != 0 || frame_info.AccumulatedFrames > 0 {
                    copy_frame_to_staging(
                        device,
                        context,
                        output.bounds,
                        &mut output.staging,
                        &mut output.format,
                        desktop_resource,
                    )?;
                }
            }
            Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => {
                // Static desktop: reuse the previously captured staging texture.
            }
            Err(e) => return Err(format!("DXGI AcquireNextFrame failed: {e}")),
        }
    }

    let _ = blit_staging_to_bgra(
        context, output, origin_x, origin_y, dst_width, dst_height, dst_bgra,
    )?;
    Ok(())
}

/// Initial acquisition path for a freshly constructed output duplication.
#[allow(clippy::too_many_arguments)]
fn capture_cold_output(
    device: &ID3D11Device,
    context: &ID3D11DeviceContext,
    output: &mut CachedOutput,
    origin_x: i32,
    origin_y: i32,
    dst_width: u32,
    dst_height: u32,
    dst_bgra: &mut [u8],
) -> Result<(), String> {
    let deadline = Instant::now() + COLD_MAX_ACQUIRE_DURATION;
    let mut captured_any_frame = false;

    loop {
        let now = Instant::now();
        let remaining_ms = deadline
            .saturating_duration_since(now)
            .as_millis()
            .min(COLD_PER_ATTEMPT_TIMEOUT_MS as u128) as u32;

        let mut frame_info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut desktop_resource = None;

        let acquire_res = unsafe {
            output.duplication.AcquireNextFrame(
                remaining_ms,
                &mut frame_info,
                &mut desktop_resource,
            )
        };

        match acquire_res {
            Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => {
                if captured_any_frame {
                    output.has_valid_frame = true;
                    return Ok(());
                }
                if Instant::now() >= deadline {
                    return Err(
                        "DXGI AcquireNextFrame timed out before receiving a frame".to_string()
                    );
                }
                continue;
            }
            Err(e) => {
                return Err(format!("DXGI AcquireNextFrame failed: {e}"));
            }
            Ok(()) => {}
        }

        {
            let _frame_guard = FrameReleaseGuard(&output.duplication);
            copy_frame_to_staging(
                device,
                context,
                output.bounds,
                &mut output.staging,
                &mut output.format,
                desktop_resource,
            )?;
        }

        let has_nonzero_rgb = blit_staging_to_bgra(
            context, output, origin_x, origin_y, dst_width, dst_height, dst_bgra,
        )?;
        captured_any_frame = true;

        // If the first frame has non-zero content or a real present timestamp, we are done.
        // Otherwise retry briefly until the deadline in case the initial frame was blank.
        if has_nonzero_rgb || frame_info.LastPresentTime != 0 || Instant::now() >= deadline {
            output.has_valid_frame = true;
            return Ok(());
        }
    }
}

fn copy_frame_to_staging(
    device: &ID3D11Device,
    context: &ID3D11DeviceContext,
    bounds: RectI,
    staging: &mut Option<ID3D11Texture2D>,
    format: &mut DXGI_FORMAT,
    desktop_resource: Option<IDXGIResource>,
) -> Result<(), String> {
    let resource = desktop_resource
        .ok_or_else(|| "DXGI AcquireNextFrame returned no desktop resource".to_string())?;
    let gpu_tex: ID3D11Texture2D = resource
        .cast()
        .map_err(|e| format!("cast desktop resource -> ID3D11Texture2D failed: {e}"))?;

    let mut src_desc = D3D11_TEXTURE2D_DESC::default();
    unsafe {
        gpu_tex.GetDesc(&mut src_desc);
    }

    if !is_supported_format(src_desc.Format) {
        return Err(format!(
            "unsupported DXGI surface format: {:?}",
            src_desc.Format
        ));
    }

    let expected_w = bounds.width() as u32;
    let expected_h = bounds.height() as u32;
    if src_desc.Width != expected_w || src_desc.Height != expected_h {
        return Err(format!(
            "DXGI texture dimensions ({}x{}) do not match output bounds ({expected_w}x{expected_h})",
            src_desc.Width, src_desc.Height
        ));
    }

    let needs_new_staging = staging.is_none() || *format != src_desc.Format;
    if needs_new_staging {
        let staging_desc = D3D11_TEXTURE2D_DESC {
            Width: src_desc.Width,
            Height: src_desc.Height,
            MipLevels: 1,
            ArraySize: 1,
            Format: src_desc.Format,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            MiscFlags: 0,
        };
        let mut created: Option<ID3D11Texture2D> = None;
        unsafe { device.CreateTexture2D(&staging_desc, None, Some(&mut created)) }
            .map_err(|e| format!("CreateTexture2D(staging) failed: {e}"))?;
        let tex =
            created.ok_or_else(|| "CreateTexture2D(staging) returned null texture".to_string())?;
        *staging = Some(tex);
        *format = src_desc.Format;
    }

    let staging_tex = staging
        .as_ref()
        .ok_or_else(|| "missing cached staging texture".to_string())?;

    unsafe {
        context.CopyResource(staging_tex, &gpu_tex);
    }

    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn blit_staging_to_bgra(
    context: &ID3D11DeviceContext,
    output: &CachedOutput,
    origin_x: i32,
    origin_y: i32,
    dst_width: u32,
    dst_height: u32,
    dst_bgra: &mut [u8],
) -> Result<bool, String> {
    let staging_tex = output
        .staging
        .as_ref()
        .ok_or_else(|| "staging texture not initialized".to_string())?;

    let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
    unsafe { context.Map(staging_tex, 0, D3D11_MAP_READ, 0, Some(&mut mapped)) }
        .map_err(|e| format!("ID3D11DeviceContext::Map failed: {e}"))?;
    let _unmap_guard = TextureUnmapGuard {
        context,
        texture: staging_tex,
    };

    if mapped.pData.is_null() {
        return Err("ID3D11DeviceContext::Map returned null pData".to_string());
    }

    let src_w = output.bounds.width() as usize;
    let src_h = output.bounds.height() as usize;
    let offset_x = (output.bounds.left - origin_x) as usize;
    let offset_y = (output.bounds.top - origin_y) as usize;
    let src_pitch = mapped.RowPitch as usize;

    let min_row_bytes = match output.format {
        DXGI_FORMAT_R16G16B16A16_FLOAT => src_w.saturating_mul(8),
        _ => src_w.saturating_mul(4),
    };
    if src_h > 0 && src_pitch < min_row_bytes {
        return Err(format!(
            "DXGI mapped row pitch ({src_pitch}) is smaller than required row bytes ({min_row_bytes})"
        ));
    }

    let has_nonzero_rgb = match output.format {
        DXGI_FORMAT_R16G16B16A16_FLOAT => hdr_rgba16f_to_bgra8(
            mapped.pData as *const u8,
            src_pitch,
            src_w,
            src_h,
            offset_x,
            offset_y,
            dst_width as usize,
            dst_height as usize,
            dst_bgra,
            sdr_white_level_to_scale(output.sdr_white_level),
        ),
        DXGI_FORMAT_B8G8R8A8_UNORM | DXGI_FORMAT_B8G8R8A8_UNORM_SRGB => blit_mapped_output(
            mapped.pData as *const u8,
            src_pitch,
            src_w,
            src_h,
            offset_x,
            offset_y,
            dst_width as usize,
            dst_height as usize,
            dst_bgra,
        ),
        other => {
            return Err(format!("unsupported cached staging format: {other:?}"));
        }
    };

    Ok(has_nonzero_rgb)
}

/// Decodes an IEEE-754 binary16 half-precision float (`u16`) into an `f32`.
///
/// Handles normal numbers, subnormals, signed zero, infinities, and NaN accurately.
#[inline]
pub(crate) fn f16_to_f32(bits: u16) -> f32 {
    let sign = ((bits >> 15) as u32) << 31;
    let exp = (bits >> 10) & 0x1F;
    let mant = bits & 0x03FF;

    if exp == 0 {
        if mant == 0 {
            return f32::from_bits(sign);
        }
        // Subnormal binary16: (-1)^sign * mant * 2^-24 (exact in f32).
        let val = (mant as f32) * (1.0 / 16_777_216.0_f32);
        return if sign != 0 { -val } else { val };
    }

    if exp == 0x1F {
        if mant == 0 {
            return f32::from_bits(sign | 0x7F80_0000);
        }
        // Quiet NaN preserving payload bits.
        return f32::from_bits(sign | 0x7FC0_0000 | ((mant as u32) << 13));
    }

    // Normal binary16: re-bias exponent from 15 to 127 (+112) and shift 10-bit mantissa to 23-bit.
    let f32_exp = ((exp as u32) + 112) << 23;
    let f32_mant = (mant as u32) << 13;
    f32::from_bits(sign | f32_exp | f32_mant)
}

/// Tone-maps a single linear scRGB HDR channel into an sRGB-encoded `u8`, calibrated
/// against the monitor's Windows `sdr_white_scale` (`SDRWhiteLevel / 1000.0`, where
/// `1.0` = 80 nits, `2.5` = 200 nits, `5.0` = 400 nits).
///
/// - Normalizes `n = linear_scrgb / sdr_white_scale`.
/// - For `n <= 0.92`: preserves exact 1:1 linear SDR response so Windows desktop UI,
///   text, and midtones render identically regardless of the Windows SDR brightness slider.
/// - For `n > 0.92`: applies a C1-continuous soft-shoulder rolloff so SDR white (`n = 1.0`)
///   maps cleanly to bright non-clipped white (`~250/255`) while HDR highlights (`n = 2.0..8.0`)
///   compress smoothly into `253..255`.
/// - Clamps NaN and negative wide-gamut values to `0`, and `+Inf` to `255`.
#[inline]
pub(crate) fn tone_map_scrgb_with_sdr_white(linear_scrgb: f32, sdr_white_scale: f32) -> u8 {
    if linear_scrgb.is_nan() || linear_scrgb <= 0.0 {
        return 0;
    }
    if linear_scrgb.is_infinite() {
        return 255;
    }

    let scale = if sdr_white_scale.is_finite() && sdr_white_scale > 0.0 {
        sdr_white_scale.clamp(1.0, 6.0)
    } else {
        DEFAULT_SDR_WHITE_SCALE
    };

    let n = linear_scrgb / scale;
    let mapped = if n <= HDR_SOFT_KNEE {
        n
    } else {
        let d = n - HDR_SOFT_KNEE;
        HDR_SOFT_KNEE + HDR_SOFT_HEADROOM * (d / (HDR_SOFT_HEADROOM + d))
    };
    let c = mapped.clamp(0.0, 1.0);

    let srgb = if c <= 0.003_130_8 {
        c * 12.92
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    };

    (srgb * 255.0 + 0.5).clamp(0.0, 255.0) as u8
}

type HdrLut = Arc<[u8; 65536]>;

/// Returns a cached 64 KiB lookup table mapping every possible IEEE-754 `f16` bit
/// pattern (`u16`) directly to its exact tone-mapped sRGB `u8` value for the given
/// quantized `sdr_white_scale`.
fn hdr_f16_to_srgb_lut(sdr_white_scale: f32) -> HdrLut {
    static LUT_CACHE: OnceLock<Mutex<Vec<(u32, HdrLut)>>> = OnceLock::new();

    let scale = if sdr_white_scale.is_finite() && sdr_white_scale > 0.0 {
        sdr_white_scale.clamp(1.0, 6.0)
    } else {
        DEFAULT_SDR_WHITE_SCALE
    };
    let key = (scale * 1000.0).round() as u32;
    let cache = LUT_CACHE.get_or_init(|| Mutex::new(Vec::new()));

    {
        let guard = cache.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, lut)) = guard.iter().find(|(k, _)| *k == key) {
            return Arc::clone(lut);
        }
    }

    let mut table = vec![0u8; 65536].into_boxed_slice();
    let quantized_scale = key as f32 / 1000.0;
    for (bits, slot) in table.iter_mut().enumerate() {
        *slot = tone_map_scrgb_with_sdr_white(f16_to_f32(bits as u16), quantized_scale);
    }
    let boxed: Box<[u8; 65536]> = table
        .try_into()
        .expect("65536-element HDR LUT conversion cannot fail");
    let lut: Arc<[u8; 65536]> = Arc::from(boxed);

    let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, existing)) = guard.iter().find(|(k, _)| *k == key) {
        return Arc::clone(existing);
    }
    if guard.len() >= HDR_LUT_CACHE_LIMIT {
        guard.remove(0);
    }
    guard.push((key, Arc::clone(&lut)));
    lut
}

/// Converts a mapped `DXGI_FORMAT_R16G16B16A16_FLOAT` HDR surface (8 bytes/pixel:
/// IEEE-754 f16 RGBA in scRGB linear space) into opaque `BGRA8` pixels in `dst_bgra`,
/// calibrated with the monitor's `sdr_white_scale`.
///
/// Returns `true` if any written pixel has a non-zero RGB channel.
#[allow(clippy::too_many_arguments)]
pub(crate) fn hdr_rgba16f_to_bgra8(
    src_ptr: *const u8,
    src_pitch: usize,
    src_w: usize,
    src_h: usize,
    dst_offset_x: usize,
    dst_offset_y: usize,
    dst_w: usize,
    dst_h: usize,
    dst_bgra: &mut [u8],
    sdr_white_scale: f32,
) -> bool {
    let lut = hdr_f16_to_srgb_lut(sdr_white_scale);
    let copy_w = src_w.min(dst_w.saturating_sub(dst_offset_x));
    let copy_h = src_h.min(dst_h.saturating_sub(dst_offset_y));
    let dst_stride = dst_w * 4;
    let mut has_nonzero_rgb = false;

    for y in 0..copy_h {
        let src_row = unsafe { std::slice::from_raw_parts(src_ptr.add(y * src_pitch), copy_w * 8) };
        let dst_start = (dst_offset_y + y) * dst_stride + dst_offset_x * 4;
        let dst_row = &mut dst_bgra[dst_start..dst_start + copy_w * 4];

        for (src_px, dst_px) in src_row
            .as_chunks::<8>()
            .0
            .iter()
            .zip(dst_row.as_chunks_mut::<4>().0.iter_mut())
        {
            let r_bits = u16::from_le_bytes([src_px[0], src_px[1]]);
            let g_bits = u16::from_le_bytes([src_px[2], src_px[3]]);
            let b_bits = u16::from_le_bytes([src_px[4], src_px[5]]);

            let r = lut[r_bits as usize];
            let g = lut[g_bits as usize];
            let b = lut[b_bits as usize];

            if !has_nonzero_rgb && (b != 0 || g != 0 || r != 0) {
                has_nonzero_rgb = true;
            }

            dst_px[0] = b;
            dst_px[1] = g;
            dst_px[2] = r;
            dst_px[3] = 0xFF;
        }
    }

    has_nonzero_rgb
}

#[allow(clippy::too_many_arguments)]
fn blit_mapped_output(
    src_ptr: *const u8,
    src_pitch: usize,
    src_w: usize,
    src_h: usize,
    dst_offset_x: usize,
    dst_offset_y: usize,
    dst_w: usize,
    dst_h: usize,
    dst_bgra: &mut [u8],
) -> bool {
    let copy_w = src_w.min(dst_w.saturating_sub(dst_offset_x));
    let copy_h = src_h.min(dst_h.saturating_sub(dst_offset_y));
    let row_bytes = copy_w * 4;
    let dst_stride = dst_w * 4;
    let mut has_nonzero_rgb = false;

    for y in 0..copy_h {
        let src_row_ptr = unsafe { src_ptr.add(y * src_pitch) };
        let dst_start = (dst_offset_y + y) * dst_stride + dst_offset_x * 4;
        let dst_slice = &mut dst_bgra[dst_start..dst_start + row_bytes];
        unsafe {
            ptr::copy_nonoverlapping(src_row_ptr, dst_slice.as_mut_ptr(), row_bytes);
        }
        for px in dst_slice.as_chunks_mut::<4>().0 {
            if !has_nonzero_rgb && (px[0] != 0 || px[1] != 0 || px[2] != 0) {
                has_nonzero_rgb = true;
            }
            px[3] = 0xFF;
        }
    }

    has_nonzero_rgb
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blit_mapped_output_respects_pitch_offset_and_alpha() {
        // 2x2 source with padded row pitch of 12 bytes (8 bytes pixels + 4 bytes padding)
        let src: [u8; 24] = [
            // Row 0: (B=10, G=20, R=30, A=0), (B=40, G=50, R=60, A=0), 4 bytes padding
            10, 20, 30, 0, 40, 50, 60, 0, 0xAA, 0xBB, 0xCC, 0xDD,
            // Row 1: (B=70, G=80, R=90, A=128), (B=100, G=110, R=120, A=255), 4 bytes padding
            70, 80, 90, 128, 100, 110, 120, 255, 0xEE, 0xFF, 0x11, 0x22,
        ];

        // 4x3 destination buffer initialized to opaque black
        let mut dst = vec![0u8; 4 * 3 * 4];
        for px in dst.as_chunks_mut::<4>().0 {
            px[3] = 0xFF;
        }

        let has_nonzero = blit_mapped_output(
            src.as_ptr(),
            12,
            2,
            2,
            1, // dst_offset_x
            1, // dst_offset_y
            4,
            3,
            &mut dst,
        );
        assert!(has_nonzero);

        // Pixel (0, 0) remains opaque black
        assert_eq!(&dst[0..4], &[0, 0, 0, 255]);
        // Pixel (1, 1) -> row 1, col 1
        let idx_1_1 = (4 + 1) * 4;
        assert_eq!(&dst[idx_1_1..idx_1_1 + 4], &[10, 20, 30, 255]);
        // Pixel (2, 1) -> row 1, col 2
        let idx_2_1 = (4 + 2) * 4;
        assert_eq!(&dst[idx_2_1..idx_2_1 + 4], &[40, 50, 60, 255]);
        // Pixel (1, 2) -> row 2, col 1
        let idx_1_2 = (2 * 4 + 1) * 4;
        assert_eq!(&dst[idx_1_2..idx_1_2 + 4], &[70, 80, 90, 255]);
        // Pixel (2, 2) -> row 2, col 2
        let idx_2_2 = (2 * 4 + 2) * 4;
        assert_eq!(&dst[idx_2_2..idx_2_2 + 4], &[100, 110, 120, 255]);
    }

    #[test]
    fn blit_mapped_output_detects_all_black_frame() {
        let src = [0u8; 16]; // 2x2 all zero
        let mut dst = vec![0u8; 16];
        let has_nonzero = blit_mapped_output(src.as_ptr(), 8, 2, 2, 0, 0, 2, 2, &mut dst);
        assert!(!has_nonzero);
        // Alpha is still forced to 0xFF
        for px in dst.as_chunks::<4>().0 {
            assert_eq!(px, &[0, 0, 0, 255]);
        }
    }

    #[test]
    fn f16_to_f32_decodes_standard_and_edge_values() {
        // +0.0 and -0.0
        let pos_zero = f16_to_f32(0x0000);
        assert_eq!(pos_zero, 0.0);
        assert!(pos_zero.is_sign_positive());

        let neg_zero = f16_to_f32(0x8000);
        assert_eq!(neg_zero, 0.0);
        assert!(neg_zero.is_sign_negative());

        // Common normal values: 1.0, 0.5, -1.0, -2.0, 2.5, 65504.0 (max f16)
        assert_eq!(f16_to_f32(0x3C00), 1.0);
        assert_eq!(f16_to_f32(0x3800), 0.5);
        assert_eq!(f16_to_f32(0xBC00), -1.0);
        assert_eq!(f16_to_f32(0xC000), -2.0);
        assert_eq!(f16_to_f32(0x4100), 2.5);
        assert_eq!(f16_to_f32(0x7BFF), 65504.0);

        // Min positive normal: 2^-14
        assert_eq!(f16_to_f32(0x0400), 2.0_f32.powi(-14));

        // Subnormals: smallest positive (2^-24), largest subnormal (1023 * 2^-24), negative subnormal
        assert_eq!(f16_to_f32(0x0001), 2.0_f32.powi(-24));
        assert_eq!(f16_to_f32(0x03FF), 1023.0 * 2.0_f32.powi(-24));
        assert_eq!(f16_to_f32(0x8001), -(2.0_f32.powi(-24)));

        // Infinities and NaN
        let pos_inf = f16_to_f32(0x7C00);
        assert!(pos_inf.is_infinite() && pos_inf.is_sign_positive());
        let neg_inf = f16_to_f32(0xFC00);
        assert!(neg_inf.is_infinite() && neg_inf.is_sign_negative());
        assert!(f16_to_f32(0x7E00).is_nan());
        assert!(f16_to_f32(0x7C01).is_nan());
    }

    #[test]
    fn tone_map_scrgb_handles_clamping_and_monotonicity() {
        let scale = DEFAULT_SDR_WHITE_SCALE; // 2.5 (200 nits)
        // Clamping: negative, zero, -Inf, NaN -> 0; +Inf and extreme HDR -> 255.
        assert_eq!(tone_map_scrgb_with_sdr_white(0.0, scale), 0);
        assert_eq!(tone_map_scrgb_with_sdr_white(-0.5, scale), 0);
        assert_eq!(tone_map_scrgb_with_sdr_white(f32::NEG_INFINITY, scale), 0);
        assert_eq!(tone_map_scrgb_with_sdr_white(f32::NAN, scale), 0);
        assert_eq!(tone_map_scrgb_with_sdr_white(f32::INFINITY, scale), 255);
        assert_eq!(tone_map_scrgb_with_sdr_white(20.0, scale), 255);

        // Strict monotonic increase across SDR-to-HDR luminance ramp.
        let v_dark = tone_map_scrgb_with_sdr_white(0.05, scale);
        let v_mid = tone_map_scrgb_with_sdr_white(0.5, scale);
        let v_sdr_ref = tone_map_scrgb_with_sdr_white(1.25, scale);
        let v_sdr_white = tone_map_scrgb_with_sdr_white(2.5, scale);
        let v_hdr_peak = tone_map_scrgb_with_sdr_white(10.0, scale);

        assert!(v_dark > 0 && v_dark < v_mid);
        assert!(v_mid < v_sdr_ref);
        assert!(v_sdr_ref < v_sdr_white);
        assert!(v_sdr_white < v_hdr_peak);
        assert_eq!(v_hdr_peak, 255);
    }

    #[test]
    fn tone_map_scrgb_with_sdr_white_is_consistent_across_sdr_slider_levels() {
        // Test low (80 nits), medium (200 nits), and high (400 nits) Windows SDR white levels.
        let levels = [1.0_f32, 2.5_f32, 5.0_f32];
        let mut sdr_white_outputs = Vec::new();
        let mut mid_gray_outputs = Vec::new();

        for scale in levels {
            // Exact SDR white (linear_scrgb == scale => n == 1.0) maps consistently to clean bright
            // non-clipped white (~250/255) across every Windows SDR brightness slider position.
            let white = tone_map_scrgb_with_sdr_white(scale, scale);
            assert!(
                (248..=252).contains(&white),
                "expected clean non-clipped SDR white (248..=252) for scale={scale}, got {white}"
            );
            sdr_white_outputs.push(white);

            // Linear 50% SDR gray (n == 0.5 <= 0.92) stays exact 1:1 sRGB (~188) at all levels.
            let mid = tone_map_scrgb_with_sdr_white(0.5 * scale, scale);
            assert_eq!(mid, 188, "expected exact 1:1 sRGB mid-gray for scale={scale}");
            mid_gray_outputs.push(mid);

            // HDR highlights above SDR white (n = 2.0 and n = 6.0) compress cleanly into 253..=255.
            let hdr_2x = tone_map_scrgb_with_sdr_white(2.0 * scale, scale);
            let hdr_6x = tone_map_scrgb_with_sdr_white(6.0 * scale, scale);
            assert!(
                hdr_2x > white && hdr_2x >= 253,
                "expected HDR 2x highlight above SDR white for scale={scale}, got {hdr_2x}"
            );
            assert_eq!(hdr_6x, 255);
        }

        // All slider positions produce identical SDR white & mid-gray sRGB output.
        assert!(sdr_white_outputs.windows(2).all(|w| w[0] == w[1]));
        assert!(mid_gray_outputs.windows(2).all(|w| w[0] == w[1]));
    }

    #[test]
    fn sdr_white_level_to_scale_clamps_and_falls_back() {
        assert_eq!(sdr_white_level_to_scale(0), DEFAULT_SDR_WHITE_SCALE);
        assert_eq!(sdr_white_level_to_scale(500), 1.0);
        assert_eq!(sdr_white_level_to_scale(1000), 1.0);
        assert_eq!(sdr_white_level_to_scale(2500), 2.5);
        assert_eq!(sdr_white_level_to_scale(5000), 5.0);
        assert_eq!(sdr_white_level_to_scale(9000), 6.0);
    }

    #[test]
    fn capture_region_dxgi_rejects_empty_rect() {
        assert!(capture_region_dxgi(RectI::new(10, 10, 10, 50)).is_err());
        assert!(capture_region_dxgi(RectI::new(10, 50, 50, 50)).is_err());
    }

    fn encode_rgba16f_pixel(r: u16, g: u16, b: u16, a: u16) -> [u8; 8] {
        let mut out = [0u8; 8];
        out[0..2].copy_from_slice(&r.to_le_bytes());
        out[2..4].copy_from_slice(&g.to_le_bytes());
        out[4..6].copy_from_slice(&b.to_le_bytes());
        out[6..8].copy_from_slice(&a.to_le_bytes());
        out
    }

    #[test]
    fn hdr_rgba16f_to_bgra8_converts_swizzles_pads_and_forces_opaque_alpha() {
        let scale = DEFAULT_SDR_WHITE_SCALE; // 2.5 (200 nits)
        // 2x2 HDR source with row pitch = 20 bytes (16 bytes pixels + 4 bytes padding).
        // (0,0): R=16.0 (0x4C00), G=0.5 (0x3800), B=0.0 (0x0000), A=0.0
        // (1,0): R=-1.0 (0xBC00), G=NaN (0x7E00), B=+Inf (0x7C00), A=0.5
        // (0,1): R=2.5 (0x4100), G=2.5 (0x4100), B=2.5 (0x4100), A=0.0
        // (1,1): R=0.0 (0x0000), G=1.0 (0x3C00), B=0.25 (0x3400), A=1.0
        let mut src = [0xCCu8; 40];
        src[0..8].copy_from_slice(&encode_rgba16f_pixel(0x4C00, 0x3800, 0x0000, 0x0000));
        src[8..16].copy_from_slice(&encode_rgba16f_pixel(0xBC00, 0x7E00, 0x7C00, 0x3800));
        src[20..28].copy_from_slice(&encode_rgba16f_pixel(0x4100, 0x4100, 0x4100, 0x0000));
        src[28..36].copy_from_slice(&encode_rgba16f_pixel(0x0000, 0x3C00, 0x3400, 0x3C00));

        // 3x3 destination initialized to opaque black
        let mut dst = vec![0u8; 3 * 3 * 4];
        for px in dst.as_chunks_mut::<4>().0 {
            px[3] = 0xFF;
        }

        let has_nonzero = hdr_rgba16f_to_bgra8(
            src.as_ptr(),
            20,
            2,
            2,
            1, // dst_offset_x
            1, // dst_offset_y
            3,
            3,
            &mut dst,
            scale,
        );
        assert!(has_nonzero);

        // Untouched border pixel (0,0) remains opaque black
        assert_eq!(&dst[0..4], &[0, 0, 0, 255]);

        // (1,1) -> R=16.0 -> 255, G=0.5 -> tone_map(0.5, scale), B=0.0 -> 0, A=255
        let idx_1_1 = (3 + 1) * 4;
        assert_eq!(
            &dst[idx_1_1..idx_1_1 + 4],
            &[0, tone_map_scrgb_with_sdr_white(0.5, scale), 255, 255]
        );

        // (2,1) -> R=-1.0 -> 0, G=NaN -> 0, B=+Inf -> 255, A=255 (verifies RGBA -> BGRA swizzle)
        let idx_2_1 = (3 + 2) * 4;
        assert_eq!(&dst[idx_2_1..idx_2_1 + 4], &[255, 0, 0, 255]);

        // (1,2) -> neutral Windows SDR desktop white (2.5, 2.5, 2.5) -> clean bright white (~250)
        let idx_1_2 = (2 * 3 + 1) * 4;
        let expected_white = tone_map_scrgb_with_sdr_white(2.5, scale);
        assert!(
            (248..=252).contains(&expected_white),
            "expected clean bright SDR white, got {expected_white}"
        );
        assert_eq!(
            &dst[idx_1_2..idx_1_2 + 4],
            &[expected_white, expected_white, expected_white, 255]
        );

        // (2,2) -> R=0.0, G=1.0, B=0.25 -> G > B > R
        let idx_2_2 = (2 * 3 + 2) * 4;
        let px = &dst[idx_2_2..idx_2_2 + 4];
        assert_eq!(px[2], 0);
        assert!(px[1] > px[0] && px[0] > 0);
        assert_eq!(px[3], 255);
    }

    #[test]
    fn hdr_rgba16f_to_bgra8_detects_all_black_frame() {
        // 2x2 all zero (including negative zero and NaN which clamp to 0)
        let mut src = [0u8; 32];
        src[0..8].copy_from_slice(&encode_rgba16f_pixel(0x0000, 0x8000, 0x7E00, 0x3C00));
        src[8..16].copy_from_slice(&encode_rgba16f_pixel(0xBC00, 0xFC00, 0x0000, 0x0000));
        let mut dst = vec![0u8; 16];

        let has_nonzero = hdr_rgba16f_to_bgra8(
            src.as_ptr(),
            16,
            2,
            2,
            0,
            0,
            2,
            2,
            &mut dst,
            DEFAULT_SDR_WHITE_SCALE,
        );
        assert!(!has_nonzero);
        for px in dst.as_chunks::<4>().0 {
            assert_eq!(px, &[0, 0, 0, 255]);
        }
    }
}
