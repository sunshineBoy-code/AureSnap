//! Screen capture backend (DXGI Desktop Duplication + GDI fallback).

pub mod dxgi;
pub mod gdi;

use crate::types::{CapturedImage, RectI};

/// Captures the entire virtual desktop, trying DXGI Desktop Duplication first
/// and automatically falling back to GDI `BitBlt` on any error.
pub fn capture_virtual_screen() -> Result<CapturedImage, String> {
    match dxgi::capture_dxgi() {
        Ok(image) => Ok(image),
        Err(dxgi_err) => gdi::capture_gdi()
            .map_err(|gdi_err| format!("DXGI capture failed ({dxgi_err}); GDI fallback failed ({gdi_err})")),
    }
}

/// Captures a specific screen region (in virtual desktop coordinates), trying DXGI
/// Desktop Duplication first (for full HDR tone-mapping support) and automatically
/// falling back to GDI `BitBlt` on any error.
pub fn capture_region(region: RectI) -> Result<CapturedImage, String> {
    match dxgi::capture_region_dxgi(region) {
        Ok(image) => Ok(image),
        Err(dxgi_err) => crate::scroll::capture_region_gdi(region).map_err(|gdi_err| {
            format!("DXGI region capture failed ({dxgi_err}); GDI fallback failed ({gdi_err})")
        }),
    }
}
