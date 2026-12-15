use super::*;

#[test]
fn abort_drag_clears_each_drag_mode_and_keeps_valid_selection() {
    let cfg = AppConfig::default();
    let screen = CapturedImage {
        origin_x: 0,
        origin_y: 0,
        width: 100,
        height: 80,
        bgra: vec![0; 32000],
    };
    let original = RectI::new(10, 10, 40, 40);
    for mode in [
        DragMode::Selecting {
            anchor: PointI::new(10, 10),
            moved: true,
        },
        DragMode::MovingSelection {
            start_cursor: PointI::new(0, 0),
            orig_rect: original,
        },
        DragMode::ResizingSelection {
            handle: ResizeHandle::BottomRight,
            orig_rect: original,
        },
        DragMode::MovingItem(PointI::new(0, 0)),
        DragMode::DrawingAnnotation,
    ] {
        let mut ctrl = OverlayController::new(
            screen.clone(),
            WindowDetector::from_rects(vec![]),
            &cfg,
            false,
        );
        ctrl.selection = Some(original);
        ctrl.drag_mode = mode;
        if mode == DragMode::DrawingAnnotation {
            ctrl.doc.begin_item(AnnotationItem {
                kind: AnnotationKind::Brush {
                    points: vec![PointF::new(30., 30.)],
                },
                color: ColorRgba::RED,
                stroke_width: 2.,
            });
        }
        assert!(ctrl.abort_drag(false));
        assert_eq!(ctrl.drag_mode, DragMode::None);
        assert_eq!(ctrl.selection, Some(original));
        if mode == DragMode::DrawingAnnotation {
            assert!(ctrl.doc.active().is_none());
        }
        assert!(!ctrl.abort_drag(false));
    }
}

#[test]
fn ime_char_events_append_cjk_and_backspace_by_scalar() {
    let cfg = AppConfig::default();
    let screen = CapturedImage {
        origin_x: 0,
        origin_y: 0,
        width: 100,
        height: 80,
        bgra: vec![0; 32000],
    };
    let mut ctrl = OverlayController::new(screen, WindowDetector::from_rects(vec![]), &cfg, false);
    ctrl.editing_text = true;
    ctrl.doc.begin_item(AnnotationItem {
        kind: AnnotationKind::Text {
            pos: PointF::new(1., 1.),
            text: String::new(),
            font_size: 12.,
        },
        color: ColorRgba::RED,
        stroke_width: 2.,
    });
    ctrl.on_char('你' as u32);
    ctrl.on_char('好' as u32);
    ctrl.on_char(8);
    let Some(AnnotationItem {
        kind: AnnotationKind::Text { text, .. },
        ..
    }) = ctrl.doc.active()
    else {
        panic!("text composition must remain active")
    };
    assert_eq!(text, "你");
}

use windows::Win32::UI::Input::KeyboardAndMouse::GetCapture;
use windows::Win32::UI::WindowsAndMessaging::SendMessageW;

struct TestWindow(HWND);
impl Drop for TestWindow {
    fn drop(&mut self) {
        unsafe {
            SetWindowLongPtrW(self.0, GWLP_USERDATA, 0);
            let _ = DestroyWindow(self.0);
        }
    }
}

fn with_overlay(test: impl FnOnce(HWND, &RefCell<OverlayController<'_>>)) {
    let cfg = AppConfig::default();
    let screen = CapturedImage {
        origin_x: 0,
        origin_y: 0,
        width: 800,
        height: 600,
        bgra: vec![0; 800 * 600 * 4],
    };
    let cell = RefCell::new(OverlayController::new(
        screen,
        WindowDetector::from_rects(vec![]),
        &cfg,
        false,
    ));
    let window = unsafe {
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(overlay_wnd_proc),
            hInstance: GetModuleHandleW(None).unwrap().into(),
            lpszClassName: w!("PrismOverlayInteractionTests"),
            ..Default::default()
        };
        assert!(RegisterClassExW(&wc) != 0 || GetLastError() == ERROR_CLASS_ALREADY_EXISTS);
        TestWindow(
            CreateWindowExW(
                WS_EX_TOOLWINDOW,
                wc.lpszClassName,
                w!(""),
                WS_POPUP,
                0,
                0,
                800,
                600,
                None,
                None,
                wc.hInstance,
                Some(&cell as *const _ as *const c_void),
            )
            .unwrap(),
        )
    };
    cell.borrow_mut().hwnd = window.0;
    test(window.0, &cell);
}

fn mouse(hwnd: HWND, msg: u32, x: i32, y: i32) {
    unsafe {
        SendMessageW(hwnd, msg, WPARAM(0), LPARAM(((y << 16) | x) as isize));
    }
}

#[test]
#[ignore = "native window lifecycle and Direct2D stress"]
fn stress_overlay_cancel() {
    crate::stress_tests::measure("overlay", 1000, || {
        with_overlay(|hwnd, cell| unsafe {
            cell.borrow_mut().init_renderer().unwrap();
            mouse(hwnd, WM_LBUTTONDOWN, 50, 50);
            mouse(hwnd, WM_MOUSEMOVE, 400, 350);
            mouse(hwnd, WM_LBUTTONUP, 400, 350);
            SendMessageW(hwnd, WM_PAINT, WPARAM(0), LPARAM(0));
            assert!(cell.borrow().renderer.is_some());
            SendMessageW(hwnd, WM_KEYDOWN, WPARAM(VK_ESCAPE.0 as usize), LPARAM(0));
            assert!(matches!(
                cell.borrow().result,
                Some(OverlayAction::Cancelled)
            ));
        });
    });
}

#[test]
fn repeat_region_roundtrips_across_virtual_desktop_layout_changes() {
    let cfg = AppConfig::default();
    for (x, y) in [(-1920, 0), (0, -1440), (-2560, -1440), (0, 0)] {
        let screen = CapturedImage {
            origin_x: x,
            origin_y: y,
            width: 6400,
            height: 3600,
            bgra: Vec::new(),
        };
        let mut ctrl =
            OverlayController::new(screen, WindowDetector::from_rects(vec![]), &cfg, false);
        let local = RectI::from_xywh(1600, 960, 1700, 1200);
        ctrl.selection = Some(local);
        let absolute = ctrl.selection_screen_rect().unwrap();
        assert_eq!(absolute, RectI::from_xywh(x + 1600, y + 960, 1700, 1200));
        assert_eq!(restore_area(absolute, &ctrl.screen), Some(local));
        ctrl.screen.width = 1920;
        ctrl.screen.height = 1080;
        assert_eq!(restore_area(absolute, &ctrl.screen), None);
    }
}

#[test]
fn close_during_drag_ends_modal_loop_before_window_cleanup() {
    use windows::Win32::UI::WindowsAndMessaging::{IsWindow, WM_CLOSE};
    with_overlay(|hwnd, cell| unsafe {
        mouse(hwnd, WM_LBUTTONDOWN, 50, 50);
        assert_eq!(GetCapture(), hwnd);
        SendMessageW(hwnd, WM_CLOSE, WPARAM(0), LPARAM(0));
        let ctrl = cell.borrow();
        assert!(ctrl.done && matches!(ctrl.result, Some(OverlayAction::Cancelled)));
        assert!(
            IsWindow(hwnd).as_bool(),
            "the modal loop owns DestroyWindow"
        );
        assert_eq!(GetCapture(), HWND::default());
        assert_eq!(ctrl.drag_mode, DragMode::None);
    });
}

#[test]
fn display_change_cancels_stale_capture_and_releases_mouse() {
    use windows::Win32::UI::WindowsAndMessaging::WM_DISPLAYCHANGE;
    with_overlay(|hwnd, cell| unsafe {
        mouse(hwnd, WM_LBUTTONDOWN, 50, 50);
        mouse(hwnd, WM_MOUSEMOVE, 400, 350);
        assert_eq!(GetCapture(), hwnd);
        SendMessageW(
            hwnd,
            WM_DISPLAYCHANGE,
            WPARAM(32),
            LPARAM((480 << 16) | 640),
        );
        assert_eq!(GetCapture(), HWND::default());
        assert_eq!(cell.borrow().drag_mode, DragMode::None);
        assert!(matches!(
            cell.borrow().result,
            Some(OverlayAction::Cancelled)
        ));
    });
}

#[test]
fn ime_committed_characters_survive_tool_switch_once() {
    use windows::Win32::UI::WindowsAndMessaging::WM_IME_CHAR;
    with_overlay(|hwnd, cell| unsafe {
        cell.borrow_mut().selection = Some(RectI::new(10, 10, 500, 400));
        cell.borrow_mut().active_tool = AnnotationTool::Text;
        mouse(hwnd, WM_LBUTTONDOWN, 100, 100);
        for ch in "输入法".encode_utf16() {
            SendMessageW(hwnd, WM_IME_CHAR, WPARAM(ch as usize), LPARAM(1));
        }
        cell.borrow_mut()
            .handle_toolbar_click(ToolbarAction::Tool(AnnotationTool::Mosaic));
        // No deferred duplicate may leak into the next text item.
        use windows::Win32::UI::WindowsAndMessaging::{PeekMessageW, PM_REMOVE};
        let mut msg = MSG::default();
        assert!(!PeekMessageW(&mut msg, hwnd, WM_CHAR, WM_CHAR, PM_REMOVE).as_bool());
        let ctrl = cell.borrow();
        assert!(!ctrl.editing_text);
        assert_eq!(ctrl.doc.items().len(), 1);
        assert!(
            matches!(&ctrl.doc.items()[0].kind, AnnotationKind::Text { text, .. } if text == "输入法")
        );
    });
}

#[test]
fn focus_loss_stops_selection_and_ignores_late_button_up() {
    with_overlay(|hwnd, cell| unsafe {
        mouse(hwnd, WM_LBUTTONDOWN, 50, 50);
        mouse(hwnd, WM_MOUSEMOVE, 400, 350);
        assert_eq!(GetCapture(), hwnd);
        SendMessageW(hwnd, WM_KILLFOCUS, WPARAM(0), LPARAM(0));
        assert_eq!(GetCapture(), HWND::default());
        mouse(hwnd, WM_MOUSEMOVE, 600, 500);
        mouse(hwnd, WM_LBUTTONUP, 600, 500);
        let ctrl = cell.borrow();
        assert_eq!(ctrl.drag_mode, DragMode::None);
        assert_eq!(ctrl.selection, Some(RectI::new(50, 50, 400, 350)));
        assert!(ctrl.toolbar.is_some());
    });
}

#[test]
fn cancel_mode_ends_drag_and_releases_capture() {
    use windows::Win32::UI::WindowsAndMessaging::WM_CANCELMODE;
    with_overlay(|hwnd, cell| unsafe {
        mouse(hwnd, WM_LBUTTONDOWN, 50, 50);
        mouse(hwnd, WM_MOUSEMOVE, 400, 350);
        assert_eq!(GetCapture(), hwnd);
        SendMessageW(hwnd, WM_CANCELMODE, WPARAM(0), LPARAM(0));
        assert_eq!(GetCapture(), HWND::default());
        assert_eq!(cell.borrow().drag_mode, DragMode::None);
    });
}

#[test]
fn capture_transfer_cancels_stroke_and_preserves_new_owner() {
    with_overlay(|hwnd, cell| unsafe {
        let other = TestWindow(
            CreateWindowExW(
                WS_EX_TOOLWINDOW,
                w!("STATIC"),
                w!(""),
                WS_POPUP,
                0,
                0,
                1,
                1,
                None,
                None,
                GetModuleHandleW(None).unwrap(),
                None,
            )
            .unwrap(),
        );
        cell.borrow_mut().selection = Some(RectI::new(10, 10, 500, 400));
        cell.borrow_mut().active_tool = AnnotationTool::Brush;
        mouse(hwnd, WM_LBUTTONDOWN, 100, 100);
        mouse(hwnd, WM_MOUSEMOVE, 300, 200);
        assert!(cell.borrow().doc.active().is_some());
        assert_eq!(SetCapture(other.0), hwnd);
        assert_eq!(cell.borrow().drag_mode, DragMode::None);
        assert!(cell.borrow().doc.active().is_none());
        mouse(hwnd, WM_LBUTTONUP, 400, 300);
        assert_eq!(GetCapture(), other.0);
        assert!(cell.borrow().doc.items().is_empty());
        ReleaseCapture().unwrap();
        mouse(hwnd, WM_LBUTTONDOWN, 100, 100);
        mouse(hwnd, WM_MOUSEMOVE, 150, 150);
        mouse(hwnd, WM_LBUTTONUP, 150, 150);
        assert_eq!(cell.borrow().doc.items().len(), 1);
    });
}

#[test]
#[ignore = "requires a Windows input context and Direct2D"]
fn native_ime_composition_follows_text_and_backspace() {
    use windows::Win32::UI::Input::Ime::{
        ImmGetCompositionWindow, ImmGetContext, ImmReleaseContext, COMPOSITIONFORM,
    };
    with_overlay(|hwnd, cell| unsafe {
        cell.borrow_mut().init_renderer().unwrap();
        cell.borrow_mut().selection = Some(RectI::new(10, 10, 500, 400));
        cell.borrow_mut().active_tool = AnnotationTool::Text;
        mouse(hwnd, WM_LBUTTONDOWN, 100, 100);
        SendMessageW(hwnd, WM_IME_STARTCOMPOSITION, WPARAM(0), LPARAM(0));
        let position = || {
            let context = ImmGetContext(hwnd);
            assert!(!context.is_invalid());
            let mut form = COMPOSITIONFORM::default();
            let read = ImmGetCompositionWindow(context, &mut form);
            let _ = ImmReleaseContext(hwnd, context);
            assert!(read.as_bool());
            assert_eq!(form.dwStyle, CFS_POINT);
            (form.ptCurrentPos.x, form.ptCurrentPos.y)
        };
        let start = position();
        assert_eq!(
            start,
            (100, 100 + cell.borrow().config.default_font_size as i32)
        );
        SendMessageW(hwnd, WM_CHAR, WPARAM('中' as usize), LPARAM(1));
        let after = position();
        assert!(after.0 > start.0 && after.1 == start.1);
        SendMessageW(hwnd, WM_CHAR, WPARAM(8), LPARAM(1));
        assert_eq!(position(), start);
    });
}

#[test]
fn ime_window_messages_keep_supplementary_cjk_and_drop_orphan_surrogates() {
    with_overlay(|hwnd, cell| unsafe {
        cell.borrow_mut().selection = Some(RectI::new(10, 10, 500, 400));
        cell.borrow_mut().active_tool = AnnotationTool::Text;
        mouse(hwnd, WM_LBUTTONDOWN, 100, 100);
        SendMessageW(hwnd, WM_IME_STARTCOMPOSITION, WPARAM(0), LPARAM(0));
        let send = |unit: u16| {
            SendMessageW(hwnd, WM_CHAR, WPARAM(unit as usize), LPARAM(1));
        };
        for unit in "\u{4e2d}\u{20000}X".encode_utf16() {
            send(unit);
        }
        send(8);
        send(0xd840);
        send(13);
        mouse(hwnd, WM_LBUTTONDOWN, 200, 200);
        send(0xdc00);
        send(65);
        send(13);
        let ctrl = cell.borrow();
        let texts: Vec<_> = ctrl
            .doc
            .items()
            .iter()
            .filter_map(|i| match &i.kind {
                AnnotationKind::Text { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(texts, ["\u{4e2d}\u{20000}", "A"]);
    });
}

#[test]
fn ime_reediting_another_label_commits_first_and_preserves_undo() {
    with_overlay(|hwnd, cell| unsafe {
        let mut ctrl = cell.borrow_mut();
        ctrl.selection = Some(RectI::new(10, 10, 500, 400));
        for (x, text) in [(100., "甲"), (300., "乙")] {
            ctrl.doc.push(AnnotationItem {
                kind: AnnotationKind::Text {
                    pos: PointF::new(x, 100.),
                    text: text.into(),
                    font_size: 16.,
                },
                color: ColorRgba::RED,
                stroke_width: 2.,
            });
        }
        drop(ctrl);
        for x in [100, 300] {
            mouse(hwnd, WM_LBUTTONDOWN, x, 101);
            mouse(hwnd, WM_LBUTTONUP, x, 101);
            mouse(hwnd, WM_LBUTTONDBLCLK, x, 101);
            mouse(hwnd, WM_LBUTTONUP, x, 101);
            assert!(cell.borrow().editing_text);
            SendMessageW(hwnd, WM_CHAR, WPARAM('字' as usize), LPARAM(1));
        }
        SendMessageW(hwnd, WM_CHAR, WPARAM(13), LPARAM(1));
        let mut ctrl = cell.borrow_mut();
        let labels = |doc: &AnnotationDoc| {
            doc.items()
                .iter()
                .map(|item| match &item.kind {
                    AnnotationKind::Text { text, .. } => text.clone(),
                    _ => panic!("unexpected item"),
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(labels(&ctrl.doc), ["甲字", "乙字"]);
        assert!(ctrl.doc.undo());
        assert_eq!(labels(&ctrl.doc), ["甲字", "乙"]);
        assert!(ctrl.doc.undo());
        assert_eq!(labels(&ctrl.doc), ["甲", "乙"]);
    });
}

#[test]
fn ime_focus_loss_and_escape_discard_incomplete_character() {
    with_overlay(|hwnd, cell| unsafe {
        cell.borrow_mut().selection = Some(RectI::new(10, 10, 500, 400));
        cell.borrow_mut().active_tool = AnnotationTool::Text;
        for interruption in [WM_KILLFOCUS, WM_KEYDOWN] {
            mouse(hwnd, WM_LBUTTONDOWN, 100, 100);
            SendMessageW(hwnd, WM_CHAR, WPARAM(0xd840), LPARAM(1));
            SendMessageW(hwnd, interruption, WPARAM(VK_ESCAPE.0 as usize), LPARAM(0));
            if interruption == WM_KEYDOWN {
                assert!(!cell.borrow().editing_text);
                mouse(hwnd, WM_LBUTTONDOWN, 200, 200);
            }
            for unit in [0xdc00, '汉' as usize, 13] {
                SendMessageW(hwnd, WM_CHAR, WPARAM(unit), LPARAM(1));
            }
        }
        let ctrl = cell.borrow();
        assert_eq!(ctrl.doc.items().len(), 2);
        for item in ctrl.doc.items() {
            assert!(matches!(&item.kind, AnnotationKind::Text { text, .. } if text == "汉"));
        }
    });
}

#[test]
fn mosaic_manual_config_respects_settings_bounds() {
    let mut cfg = AppConfig::default();
    for (size, expected) in [(0, 2), (10, 10), (u32::MAX, 256)] {
        cfg.mosaic_block_size = size;
        let screen = CapturedImage {
            origin_x: 0,
            origin_y: 0,
            width: 40,
            height: 40,
            bgra: vec![255; 6400],
        };
        let mut ctrl =
            OverlayController::new(screen, WindowDetector::from_rects(vec![]), &cfg, false);
        ctrl.active_tool = AnnotationTool::Mosaic;
        ctrl.begin_annotation_at(PointI::new(20, 20));
        let AnnotationKind::Mosaic { block_size, .. } = ctrl.doc.active().unwrap().kind else {
            panic!("expected a mosaic");
        };
        assert_eq!(block_size, expected);
    }
}

#[test]
fn mosaic_preview_and_export_share_tile_coverage_and_base_colors() {
    use crate::render::overlay_draw::draw_mosaic_preview;
    use windows::Win32::Foundation::COLORREF;
    use windows::Win32::Graphics::Direct2D::Common::{
        D2D1_ALPHA_MODE_IGNORE, D2D1_PIXEL_FORMAT, D2D_SIZE_U,
    };
    use windows::Win32::Graphics::Direct2D::{
        D2D1_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR, D2D1_BITMAP_PROPERTIES,
        D2D1_RENDER_TARGET_PROPERTIES, D2D1_RENDER_TARGET_TYPE_SOFTWARE,
    };
    use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
    use windows::Win32::Graphics::Gdi::{
        CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, GetDC, GetPixel,
        ReleaseDC, SelectObject,
    };

    let mut pixels = Vec::new();
    for y in 0..40 {
        for x in 0..40 {
            pixels.extend_from_slice(&[(x * 19 + y * 31) as u8, (y * 6) as u8, (x * 5) as u8, 255]);
        }
    }
    let base = CapturedImage {
        origin_x: -80,
        origin_y: 15,
        width: 40,
        height: 40,
        bgra: pixels,
    };
    let cfg = AppConfig::default();
    unsafe {
        let factory = crate::render::d2d::get_or_create_d2d_factory().unwrap();
        let format = D2D1_PIXEL_FORMAT {
            format: DXGI_FORMAT_B8G8R8A8_UNORM,
            alphaMode: D2D1_ALPHA_MODE_IGNORE,
        };
        let target = factory
            .CreateDCRenderTarget(&D2D1_RENDER_TARGET_PROPERTIES {
                pixelFormat: format,
                dpiX: 96.,
                dpiY: 96.,
                r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
                ..Default::default()
            })
            .unwrap();
        let screen_dc = GetDC(HWND::default());
        let dc = CreateCompatibleDC(screen_dc);
        let bitmap = CreateCompatibleBitmap(screen_dc, 40, 40);
        let old = SelectObject(dc, bitmap);
        let bounds = RECT {
            left: 0,
            top: 0,
            right: 40,
            bottom: 40,
        };
        target.BindDC(dc, &bounds).unwrap();
        let bg = target
            .CreateBitmap(
                D2D_SIZE_U {
                    width: 40,
                    height: 40,
                },
                Some(base.bgra.as_ptr().cast()),
                160,
                &D2D1_BITMAP_PROPERTIES {
                    pixelFormat: format,
                    dpiX: 96.,
                    dpiY: 96.,
                },
            )
            .unwrap();
        let brush = target
            .CreateSolidColorBrush(&Default::default(), None)
            .unwrap();
        let mut mismatches = Vec::new();
        for (sel, points, block_size) in [
            (RectI::new(0, 0, 40, 40), vec![PointF::new(20., 20.)], 8),
            (
                RectI::new(3, 5, 38, 36),
                vec![
                    PointF::new(-2., 1.),
                    PointF::new(30.5, 27.),
                    PointF::new(39., 39.),
                ],
                7,
            ),
            (RectI::new(9, 4, 33, 32), vec![PointF::new(33., 32.)], 10),
        ] {
            let mut ctrl = OverlayController::new(
                base.clone(),
                WindowDetector::from_rects(vec![]),
                &cfg,
                false,
            );
            ctrl.selection = Some(sel);
            ctrl.doc.push(AnnotationItem {
                kind: AnnotationKind::Mosaic {
                    points: points.clone(),
                    block_size,
                },
                color: ColorRgba::BLACK,
                stroke_width: 4.,
            });
            let (exported, _, _) = ctrl.finalize_image().unwrap();
            let png = exported.encode_png().unwrap();
            let decoded = CapturedImage::decode_png(&png).unwrap();
            assert_eq!(decoded.bgra, exported.bgra);
            assert_ne!(decoded.bgra, base.crop(sel).unwrap().bgra);
            target.BeginDraw();
            target.DrawBitmap(
                &bg,
                None,
                1.,
                D2D1_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
                None,
            );
            draw_mosaic_preview(&target, &brush, &base, sel, &points, 4., block_size);
            target.EndDraw(None, None).unwrap();
            let mut count = 0;
            for y in sel.top..sel.bottom {
                for x in sel.left..sel.right {
                    let c = exported.sample_pixel(x - sel.left, y - sel.top).unwrap();
                    let expected = COLORREF(c.r as u32 | (c.g as u32) << 8 | (c.b as u32) << 16);
                    if GetPixel(dc, x, y) != expected {
                        count += 1;
                    }
                }
            }
            if count != 0 {
                mismatches.push((sel, count));
            }
        }
        SelectObject(dc, old);
        let _ = DeleteObject(bitmap);
        let _ = DeleteDC(dc);
        ReleaseDC(HWND::default(), screen_dc);
        assert!(
            mismatches.is_empty(),
            "RGB mismatches by selection: {mismatches:?}"
        );
    }
}
