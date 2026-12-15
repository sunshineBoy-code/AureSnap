//! Opt-in process-wide measurements. Run release tests with --test-threads=1 --nocapture.
use crate::annotation::{
    composite_annotations, mosaic_spans, AnnotationDoc, AnnotationItem, AnnotationKind,
};
use crate::types::{CapturedImage, ColorRgba, PointF, RectI};
use std::mem::size_of;
use std::time::Instant;
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::System::Diagnostics::ToolHelp::*;
use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX};
use windows::Win32::System::Threading::*;

#[derive(Debug)]
struct Usage {
    private_kib: usize,
    working_kib: usize,
    gdi: u32,
    user: u32,
    handles: u32,
    threads: u32,
}

fn sample() -> Usage {
    unsafe {
        let process = GetCurrentProcess();
        let mut mem = PROCESS_MEMORY_COUNTERS_EX::default();
        GetProcessMemoryInfo(
            process,
            (&mut mem as *mut PROCESS_MEMORY_COUNTERS_EX).cast(),
            size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
        )
        .unwrap();
        let mut handles = 0;
        GetProcessHandleCount(process, &mut handles).unwrap();
        let mut threads = 0;
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0).unwrap();
        let mut entry = THREADENTRY32 {
            dwSize: size_of::<THREADENTRY32>() as u32,
            ..Default::default()
        };
        let mut next = Thread32First(snapshot, &mut entry);
        while next.is_ok() {
            if entry.th32OwnerProcessID == GetCurrentProcessId() {
                threads += 1;
            }
            next = Thread32Next(snapshot, &mut entry);
        }
        CloseHandle(snapshot).unwrap();
        assert!(threads > 0);
        Usage {
            private_kib: mem.PrivateUsage / 1024,
            working_kib: mem.WorkingSetSize / 1024,
            gdi: GetGuiResources(process, GR_GDIOBJECTS),
            user: GetGuiResources(process, GR_USEROBJECTS),
            handles,
            threads,
        }
    }
}

pub(crate) fn measure(label: &str, count: usize, mut cycle: impl FnMut()) {
    for _ in 0..10 {
        cycle();
    }
    let start = Instant::now();
    let mut samples = Vec::new();
    for batch in 0..=5 {
        if batch > 0 {
            for _ in 0..count / 5 {
                cycle();
            }
        }
        let usage = sample();
        println!(
            "stress::{label} n={} elapsed={:?} private={}KiB ws={}KiB GDI={} USER={} handles={} threads={}",
            batch * count / 5, start.elapsed(), usage.private_kib, usage.working_kib,
            usage.gdi, usage.user, usage.handles, usage.threads
        );
        samples.push(usage);
    }
    let (first, last) = (&samples[0], &samples[5]);
    assert!(
        last.gdi <= first.gdi + 2 && last.user <= first.user + 2,
        "{label}: GUI objects grew"
    );
    assert!(
        last.handles <= first.handles + 16 && last.threads <= first.threads + 4,
        "{label}: handles/threads grew"
    );
    assert!(
        last.private_kib <= first.private_kib + 16 * 1024,
        "{label}: private commit grew"
    );
}

fn pattern(w: u32, h: u32) -> CapturedImage {
    let mut bgra = Vec::with_capacity((w * h * 4) as usize);
    for i in 0..w * h {
        bgra.extend_from_slice(&(i.wrapping_mul(2654435761) | 0xff000000).to_le_bytes());
    }
    CapturedImage {
        origin_x: 0,
        origin_y: 0,
        width: w,
        height: h,
        bgra,
    }
}

#[test]
#[ignore = "requires desktop duplication, captures stay in memory"]
fn stress_dxgi_capture() {
    measure("dxgi", 1000, || {
        let image = crate::capture::dxgi::capture_dxgi().unwrap();
        assert_eq!(image.bgra.len(), image.stride() * image.height as usize);
    });
}

#[test]
#[ignore = "needs an interactive desktop, captures stay in memory"]
fn stress_gdi_capture() {
    measure("gdi", 1000, || {
        let image = crate::capture::gdi::capture_gdi().unwrap();
        assert_eq!(image.bgra.len(), image.stride() * image.height as usize);
    });
}

#[test]
#[ignore = "process-wide measurements"]
fn stress_clipboard_codec() {
    use crate::platform::clipboard::*;
    let image = pattern(1920, 1080);
    measure("dib", 500, || {
        let bytes = encode_dibv5_bytes(&image).unwrap();
        assert!(decode_dib_bytes(&bytes).unwrap().bgra == image.bgra);
    });
}

#[test]
#[ignore = "process-wide measurements"]
fn stress_gdi_text_and_undo() {
    let image = pattern(320, 160);
    let mut doc = AnnotationDoc::new();
    measure("text", 1000, || {
        let note = crate::pin::render_text_to_pin_image("Hello 中文").unwrap();
        assert!(note.width > 0);
        doc.push(AnnotationItem {
            kind: AnnotationKind::Text {
                pos: PointF::new(10., 10.),
                text: "文字 Test".into(),
                font_size: 18.,
            },
            color: ColorRgba::RED,
            stroke_width: 2.,
        });
        assert!(doc.undo() && doc.redo());
        assert!(composite_annotations(&image, &doc, 0., 0.).bgra != image.bgra);
        doc.clear();
        assert!(doc.items().is_empty());
    });
}

#[test]
#[ignore = "process-wide measurements"]
fn stress_long_scroll() {
    use crate::scroll::stitch::ScrollStitcher;
    let image = pattern(1024, 8192);
    measure("stitch", 100, || {
        let mut stitcher = ScrollStitcher::default();
        for i in 0..15 {
            stitcher.push_frame(
                image
                    .crop(RectI::from_xywh(0, i * 512, 1024, 1024))
                    .unwrap(),
            );
        }
        let output = stitcher.into_image().unwrap();
        assert_eq!(output.height, 8192);
        assert!(output.bgra == image.bgra);
    });
}

#[test]
#[ignore = "4K benchmark, run with --release --nocapture"]
fn stress_mosaic_4k() {
    use windows::Win32::Foundation::RECT;
    use windows::Win32::Graphics::{
        Direct2D::Common::*, Direct2D::*, Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM, Gdi::*,
    };
    let image = pattern(3840, 2160);
    let area = RectI::new(0, 0, 3840, 2160);
    unsafe {
        let factory = crate::render::d2d::get_or_create_d2d_factory().unwrap();
        let target = factory
            .CreateDCRenderTarget(&D2D1_RENDER_TARGET_PROPERTIES {
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_IGNORE,
                },
                dpiX: 96.,
                dpiY: 96.,
                r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
                ..Default::default()
            })
            .unwrap();
        let dc = CreateCompatibleDC(None);
        let bitmap = CreateBitmap(3840, 2160, 1, 32, None);
        let old = SelectObject(dc, bitmap);
        target
            .BindDC(
                dc,
                &RECT {
                    left: 0,
                    top: 0,
                    right: 3840,
                    bottom: 2160,
                },
            )
            .unwrap();
        let brush = target
            .CreateSolidColorBrush(&Default::default(), None)
            .unwrap();
        let a = PointF::new(0., 0.);
        let b = PointF::new(3839., 2159.);
        for (label, points, block) in [
            ("diagonal", vec![a, b], 12),
            (
                "dense",
                (0..1001)
                    .map(|i| PointF::new(i as f32 * 3.8, 1080. + (i as f32 * 0.03).sin() * 240.))
                    .collect(),
                12,
            ),
            ("retrace", vec![a, b, a, b, a, b], 32),
            ("wide", vec![a, b], 256),
        ] {
            let mut doc = AnnotationDoc::new();
            doc.push(AnnotationItem {
                kind: AnnotationKind::Mosaic {
                    points: points.clone(),
                    block_size: block,
                },
                color: ColorRgba::BLACK,
                stroke_width: 4.,
            });
            let mut times = [Vec::new(), Vec::new(), Vec::new()];
            let mut calls = 0;
            for i in 0..8 {
                calls = 0;
                let start = Instant::now();
                mosaic_spans(&image, area, &points, 4., block, |r, c| {
                    std::hint::black_box((r, c));
                    calls += 1;
                });
                let cpu = start.elapsed();
                let start = Instant::now();
                target.BeginDraw();
                crate::render::overlay_draw::draw_mosaic_preview(
                    &target, &brush, &image, area, &points, 4., block,
                );
                target.EndDraw(None, None).unwrap();
                let preview = start.elapsed();
                let start = Instant::now();
                let out = composite_annotations(&image, &doc, 0., 0.);
                let export = start.elapsed();
                assert!(out.bgra != image.bgra && calls > 0);
                if i > 0 {
                    for (t, v) in times.iter_mut().zip([cpu, preview, export]) {
                        t.push(v.as_micros());
                    }
                }
            }
            // The fixed dense/retraced paths must stay below their old 76k/54k draw calls.
            assert!(calls < 20_000, "{label}: excessive overdraw ({calls})");
            println!(
                "stress::4k {label} calls={calls} median_us [spans,preview,export]={:?}",
                times.map(|mut t| {
                    t.sort_unstable();
                    t[3]
                })
            );
        }
        drop(target);
        SelectObject(dc, old);
        assert!(DeleteObject(bitmap).as_bool());
        assert!(DeleteDC(dc).as_bool());
    }
}

#[test]
#[ignore = "requires a hardware D3D11 adapter and Direct2D"]
fn gpu_mosaic_4k_matches_export() {
    use windows::core::Interface;
    use windows::Win32::Graphics::{
        Direct2D::Common::*, Direct2D::*, Direct3D::D3D_DRIVER_TYPE_HARDWARE, Direct3D11::*,
        Dxgi::Common::*, Dxgi::IDXGISurface,
    };
    let image = pattern(3840, 2160);
    let area = RectI::new(13, 17, 3837, 2149);
    let points = vec![
        PointF::new(0., 0.),
        PointF::new(3839., 2159.),
        PointF::new(0., 0.),
        PointF::new(3837.5, 17.5),
        PointF::new(3801., 2149.),
        PointF::new(230., 1863.5),
    ];
    let block_size = 37;
    let mut doc = AnnotationDoc::new();
    doc.push(AnnotationItem {
        kind: AnnotationKind::Mosaic {
            points: points.clone(),
            block_size,
        },
        color: ColorRgba::BLACK,
        stroke_width: 4.,
    });
    let cropped = image.crop(area).unwrap();
    let out = composite_annotations(&cropped, &doc, area.left as f32, area.top as f32);
    assert!(out.bgra != cropped.bgra);
    let mut expected = image.clone();
    for (y, row) in out.bgra.chunks_exact(out.stride()).enumerate() {
        let start = (area.top as usize + y) * image.stride() + area.left as usize * 4;
        expected.bgra[start..start + row.len()].copy_from_slice(row);
    }
    unsafe {
        let (mut device, mut context) = (None, None);
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            None,
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut context),
        )
        .unwrap();
        let (device, context) = (device.unwrap(), context.unwrap());
        let desc = D3D11_TEXTURE2D_DESC {
            Width: image.width,
            Height: image.height,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
            ..Default::default()
        };
        let data = D3D11_SUBRESOURCE_DATA {
            pSysMem: image.bgra.as_ptr().cast(),
            SysMemPitch: image.stride() as u32,
            ..Default::default()
        };
        let mut texture = None;
        device
            .CreateTexture2D(&desc, Some(&data), Some(&mut texture))
            .unwrap();
        let texture = texture.unwrap();
        let surface: IDXGISurface = texture.cast().unwrap();
        let factory = crate::render::d2d::get_or_create_d2d_factory().unwrap();
        let target = factory
            .CreateDxgiSurfaceRenderTarget(
                &surface,
                &D2D1_RENDER_TARGET_PROPERTIES {
                    pixelFormat: D2D1_PIXEL_FORMAT {
                        format: desc.Format,
                        alphaMode: D2D1_ALPHA_MODE_IGNORE,
                    },
                    dpiX: 96.,
                    dpiY: 96.,
                    r#type: D2D1_RENDER_TARGET_TYPE_HARDWARE,
                    ..Default::default()
                },
            )
            .unwrap();
        let brush = target
            .CreateSolidColorBrush(&Default::default(), None)
            .unwrap();
        target.BeginDraw();
        crate::render::overlay_draw::draw_mosaic_preview(
            &target, &brush, &image, area, &points, 4., block_size,
        );
        target.EndDraw(None, None).unwrap();
        let mut staging = None;
        device
            .CreateTexture2D(
                &D3D11_TEXTURE2D_DESC {
                    Usage: D3D11_USAGE_STAGING,
                    BindFlags: 0,
                    CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                    ..desc
                },
                None,
                Some(&mut staging),
            )
            .unwrap();
        let staging = staging.unwrap();
        context.CopyResource(&staging, &texture);
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        context
            .Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
            .unwrap();
        let pitch = mapped.RowPitch as usize;
        assert!(!mapped.pData.is_null() && pitch >= image.stride());
        let mut mismatches = 0;
        for (y, row) in expected.bgra.chunks_exact(image.stride()).enumerate() {
            let gpu =
                std::slice::from_raw_parts(mapped.pData.cast::<u8>().add(y * pitch), row.len());
            // D2D ignores alpha on this render target. Check RGB and the untouched border.
            mismatches += gpu
                .as_chunks::<4>()
                .0
                .iter()
                .zip(row.as_chunks::<4>().0.iter())
                .filter(|(a, b)| a[..3] != b[..3])
                .count();
        }
        context.Unmap(&staging, 0);
        println!(
            "GPU 4K: {} RGB pixels, {mismatches} mismatches",
            image.width * image.height
        );
        assert_eq!(mismatches, 0);
    }
}
