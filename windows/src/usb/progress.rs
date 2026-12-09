//! 提权子进程的进度窗：深色自绘（对齐主窗口配色）+ 工作时间线。
//!
//! 三条硬要求：
//! 1. **不能卡在"未响应"**：干活必须放在工作线程，UI 线程只泵消息 + 每秒刷新
//!    已用时间。`wdi_install_driver` 一次就要 39 s，跑在 UI 线程上必然假死。
//! 2. **样式要和主窗口一致**：主窗口是 iced 深色（背景 #14141A、卡片 #212129、
//!    边框 #333340、强调色 #00CC73），这里用同一套色值 + 同款字体自绘。
//! 3. 建窗失败不影响干活：返回 None，调用方退化成"只有结果弹框"。

use std::cell::RefCell;
use std::sync::mpsc::Receiver;
use std::time::Duration;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CLEARTYPE_QUALITY, CreateFontW, CreateSolidBrush, DEFAULT_CHARSET, DEFAULT_PITCH,
    ScreenToClient,
    DT_CALCRECT, DT_CENTER, DT_LEFT, DT_RIGHT, DT_SINGLELINE, DT_VCENTER, DT_WORDBREAK, DeleteObject,
    DrawTextW, EndPaint, FONT_CLIP_PRECISION, FONT_OUTPUT_PRECISION, FillRect, FW_BOLD, FW_NORMAL,
    GetDC, GetStockObject, HBRUSH, HFONT, PAINTSTRUCT, ReleaseDC, SelectObject, SetBkMode,
    SetTextColor, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, GetSystemMetrics,
    HTCAPTION, HTCLIENT, IDC_ARROW, LoadCursorW, PeekMessageW, PostQuitMessage, RegisterClassW,
    SM_CXSCREEN, SM_CYSCREEN, SW_SHOW, SetForegroundWindow, ShowWindow, TranslateMessage, WM_CLOSE,
    WM_DESTROY, WM_KEYDOWN, WM_LBUTTONUP, WM_NCHITTEST, WM_PAINT, WNDCLASSW, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_POPUP, WS_VISIBLE,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{VK_ESCAPE, VK_RETURN};
use windows::core::{PCWSTR, w};

// ── 主窗口配色（ui.rs 里同一套色值，改一处要同步）───────────────────
const BG: u32 = rgb(20, 20, 26); // #14141A
const BORDER: u32 = rgb(51, 51, 64); // #333340
const TRACK: u32 = rgb(33, 33, 41); // #212129
const ACCENT: u32 = rgb(0, 204, 115); // #00CC73
const TEXT: u32 = rgb(235, 235, 240);
const DIM: u32 = rgb(140, 140, 153);
const RED: u32 = rgb(242, 64, 77); // 与 ui.rs 的 red 一致

const fn rgb(r: u32, g: u32, b: u32) -> u32 {
    r | (g << 8) | (b << 16)
}

const WIDTH: i32 = 480;
const HEIGHT: i32 = 148;

struct Gdi {
    title_font: HFONT,
    body_font: HFONT,
    bg: HBRUSH,
    border: HBRUSH,
    track: HBRUSH,
    accent: HBRUSH,
}

impl Drop for Gdi {
    fn drop(&mut self) {
        unsafe {
            let _ = DeleteObject(self.title_font.into());
            let _ = DeleteObject(self.body_font.into());
            for brush in [self.bg, self.border, self.track, self.accent] {
                let _ = DeleteObject(brush.into());
            }
        }
    }
}

#[derive(Default)]
struct PaintState {
    title: String,
    step: String,
    done: usize,
    total: usize,
    elapsed: Duration,
}

thread_local! {
    static PAINT: RefCell<PaintState> = RefCell::new(PaintState::default());
    static GDI: RefCell<Option<Gdi>> = const { RefCell::new(None) };
}

pub(crate) struct ProgressWindow {
    hwnd: HWND,
}

impl ProgressWindow {
    /// 建窗并立即显示。失败返回 None（调用方照常干活，只是没有进度窗）。
    pub(crate) fn show(title: &str, total: usize) -> Option<Self> {
        let gdi = Gdi::create()?;
        PAINT.with(|state| {
            let mut state = state.borrow_mut();
            state.title = title.to_string();
            state.total = total.max(1);
        });
        GDI.with(|slot| *slot.borrow_mut() = Some(gdi));

        unsafe {
            let instance = GetModuleHandleW(None).ok()?;
            let class = w!("UDP2CAL_DriverProgress");
            let wc = WNDCLASSW {
                lpszClassName: class,
                lpfnWndProc: Some(wndproc),
                hInstance: instance.into(),
                // 不给光标，Windows 会一直显示"箭头 + 转圈"（app starting）——
                // 用户看到的就是"鼠标一直在转圈"。必须显式给箭头。
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                ..Default::default()
            };
            // 第二次安装会重复注册失败，无所谓
            RegisterClassW(&wc);

            let screen_w = GetSystemMetrics(SM_CXSCREEN);
            let screen_h = GetSystemMetrics(SM_CYSCREEN);
            let hwnd = CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
                class,
                PCWSTR::null(),
                WS_POPUP | WS_VISIBLE,
                (screen_w - WIDTH) / 2,
                (screen_h - HEIGHT) / 3,
                WIDTH,
                HEIGHT,
                None,
                None,
                Some(instance.into()),
                None,
            )
            .ok()?;
            let _ = ShowWindow(hwnd, SW_SHOW);
            Some(Self { hwnd })
        }
    }

    /// 泵消息 + 重绘。返回 false 表示窗口被外部销毁。
    pub(crate) fn tick(&self, rx: &Receiver<crate::usb::driver::Progress>, elapsed: Duration) {
        while let Ok(progress) = rx.try_recv() {
            PAINT.with(|state| {
                let mut state = state.borrow_mut();
                state.step = progress.text;
                state.done = progress.done;
                state.total = progress.total.max(1);
            });
        }
        PAINT.with(|state| state.borrow_mut().elapsed = elapsed);
        unsafe {
            let mut msg = std::mem::zeroed();
            while PeekMessageW(
                &mut msg,
                None,
                0,
                0,
                windows::Win32::UI::WindowsAndMessaging::PM_REMOVE,
            )
            .as_bool()
            {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            // 直接重绘：进度变化不需要排队等 WM_PAINT
            let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(self.hwnd), None, false);
            let _ = windows::Win32::Graphics::Gdi::UpdateWindow(self.hwnd);
        }
    }
}

impl Drop for ProgressWindow {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
        GDI.with(|slot| *slot.borrow_mut() = None);
    }
}

impl Gdi {
    fn create() -> Option<Self> {
        unsafe {
            let face: Vec<u16> = "Microsoft YaHei".encode_utf16().chain([0]).collect();
            let face = PCWSTR::from_raw(face.as_ptr());
            let title_font = CreateFontW(
                -17,
                0,
                0,
                0,
                FW_BOLD.0 as i32,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                FONT_OUTPUT_PRECISION(0),
                FONT_CLIP_PRECISION(0),
                CLEARTYPE_QUALITY,
                DEFAULT_PITCH.0 as u32,
                face,
            );
            let body_font = CreateFontW(
                -14,
                0,
                0,
                0,
                FW_NORMAL.0 as i32,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                FONT_OUTPUT_PRECISION(0),
                FONT_CLIP_PRECISION(0),
                CLEARTYPE_QUALITY,
                DEFAULT_PITCH.0 as u32,
                face,
            );
            if title_font.0.is_null() || body_font.0.is_null() {
                return None;
            }
            Some(Self {
                title_font,
                body_font,
                bg: CreateSolidBrush(windows::Win32::Foundation::COLORREF(BG)),
                border: CreateSolidBrush(windows::Win32::Foundation::COLORREF(BORDER)),
                track: CreateSolidBrush(windows::Win32::Foundation::COLORREF(TRACK)),
                accent: CreateSolidBrush(windows::Win32::Foundation::COLORREF(ACCENT)),
            })
        }
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_CLOSE {
        // 没有关闭按钮（无标题栏），Alt+F4 也要忽略：中途关掉会留下半删状态
        return LRESULT(0);
    }
    if msg == WM_PAINT {
        unsafe { paint(hwnd) };
        return LRESULT(0);
    }
    if msg == WM_NCHITTEST {
        // 无标题栏仍可拖动：整窗都当成标题栏
        return LRESULT(HTCAPTION as isize);
    }
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

unsafe fn paint(hwnd: HWND) {
    let mut ps = PAINTSTRUCT::default();
    let hdc = unsafe { BeginPaint(hwnd, &mut ps) };
    let mut client = RECT::default();
    unsafe {
        let _ = windows::Win32::UI::WindowsAndMessaging::GetClientRect(hwnd, &mut client);
    }
    let gdi = GDI.with(|slot| slot.borrow_mut().take());
    let Some(gdi) = gdi else { return };
    let state = PAINT.with(|state| {
        let s = state.borrow();
        (s.title.clone(), s.step.clone(), s.done, s.total, s.elapsed)
    });
    unsafe {
        // 背景 + 1px 边框
        let _ = FillRect(hdc, &client, gdi.bg);
        let outer = RECT { left: 0, top: 0, right: client.right, bottom: 1 };
        let _ = FillRect(hdc, &outer, gdi.border);
        let _ = FillRect(hdc, &RECT { left: 0, top: client.bottom - 1, right: client.right, bottom: client.bottom }, gdi.border);
        let _ = FillRect(hdc, &RECT { left: 0, top: 0, right: 1, bottom: client.bottom }, gdi.border);
        let _ = FillRect(hdc, &RECT { left: client.right - 1, top: 0, right: client.right, bottom: client.bottom }, gdi.border);

        let _ = SetBkMode(hdc, TRANSPARENT);

        // 标题
        let _ = SelectObject(hdc, gdi.title_font.into());
        let _ = SetTextColor(hdc, windows::Win32::Foundation::COLORREF(TEXT));
        let mut title_w = wide(&state.0);
        let mut rect = RECT { left: 24, top: 22, right: client.right - 24, bottom: 22 + 26 };
        let _ = DrawTextW(hdc, &mut title_w, &mut rect, DT_LEFT | DT_SINGLELINE);

        // 当前步骤
        let _ = SelectObject(hdc, gdi.body_font.into());
        let _ = SetTextColor(hdc, windows::Win32::Foundation::COLORREF(TEXT));
        let step_text = if state.1.is_empty() {
            crate::i18n::t("drv.preparing")
        } else {
            state.1.clone()
        };
        let mut step_w = wide(&step_text);
        let mut rect = RECT { left: 24, top: 58, right: client.right - 24, bottom: 58 + 22 };
        let _ = DrawTextW(hdc, &mut step_w, &mut rect, DT_LEFT | DT_SINGLELINE);

        // 进度槽 + 进度
        let track = RECT { left: 24, top: 92, right: client.right - 24, bottom: 92 + 8 };
        let _ = FillRect(hdc, &track, gdi.track);
        let ratio = if state.3 == 0 { 0.0 } else { (state.2 as f32 / state.3 as f32).clamp(0.0, 1.0) };
        let filled = track.left + ((track.right - track.left) as f32 * ratio) as i32;
        if filled > track.left {
            let bar = RECT { left: track.left, top: track.top, right: filled, bottom: track.bottom };
            let _ = FillRect(hdc, &bar, gdi.accent);
        }

        // 右下角已用时间：哪怕这一步要 39 s，数字也在动，不会看着像卡死
        let _ = SetTextColor(hdc, windows::Win32::Foundation::COLORREF(DIM));
        let mut elapsed_w = wide(&format!("{:.0}s", state.4.as_secs_f32()));
        let mut rect = RECT { left: client.right - 100, top: 108, right: client.right - 24, bottom: 108 + 20 };
        let _ = DrawTextW(hdc, &mut elapsed_w, &mut rect, DT_RIGHT | DT_SINGLELINE);

        let _ = SelectObject(hdc, GetStockObject(windows::Win32::Graphics::Gdi::DEFAULT_GUI_FONT));
    }
    GDI.with(|slot| *slot.borrow_mut() = Some(gdi));
    let _ = unsafe { EndPaint(hwnd, &ps) };
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}
#[cfg(test)]
mod smoke {
    use super::*;

    /// 建窗 → 喂进度 → 重绘 → 销毁：只验证 Win32/GDI 调用序列不崩。
    /// 没有桌面时 `show` 返回 None（不 panic），因此不强断言。
    #[test]
    fn progress_window_lifecycle() {
        let (tx, rx) = std::sync::mpsc::channel();
        let Some(window) = ProgressWindow::show("UDP2CAL — 测试", 4) else {
            println!("进度窗创建失败（无桌面？）");
            return;
        };
        let _ = tx.send(crate::usb::driver::Progress {
            done: 1,
            total: 4,
            text: "绑定 2d95:6012 MI_00…".into(),
        });
        window.tick(&rx, std::time::Duration::from_millis(900));
        let _ = tx.send(crate::usb::driver::Progress {
            done: 3,
            total: 4,
            text: "预装 AOA 驱动包…".into(),
        });
        window.tick(&rx, std::time::Duration::from_millis(42_000));
        std::thread::sleep(std::time::Duration::from_millis(150));
        drop(window);
    }
}

// ── 结果弹窗（与进度窗同一套配色）────────────────────────────────────
//
// 以前用的是系统 MessageBox：白底、亮蓝按钮，和主窗口/进度窗完全两个世界。
// 这里自绘一个深色框，回车 / ESC / 点「确定」都能关。

struct MsgState {
    title: String,
    body: String,
    button: RECT,
    width: i32,
    height: i32,
    /// 成功 → 强调色按钮；需要用户动手 → 红色
    ok: bool,
}

thread_local! {
    static MSG: RefCell<Option<MsgState>> = const { RefCell::new(None) };
}

/// 深色结果弹窗（阻塞到用户关闭）。
///
/// 建窗失败时退回系统 MessageBox：结果一定要让用户看到。
pub(crate) fn show_message(title: &str, body: &str, ok: bool) {
    unsafe {
        let Ok(instance) = GetModuleHandleW(None) else {
            return fallback(title, body);
        };
        let Some(gdi) = Gdi::create() else {
            return fallback(title, body);
        };

        let width = 520i32;
        // 先量正文高度，窗口按内容长
        let screen_dc = GetDC(None);
        let mut body_w = wide(body);
        let mut calc = RECT {
            left: 0,
            top: 0,
            right: width - 48,
            bottom: 0,
        };
        let _ = SelectObject(screen_dc, gdi.body_font.into());
        let _ = DrawTextW(screen_dc, &mut body_w, &mut calc, DT_CALCRECT | DT_WORDBREAK);
        let _ = ReleaseDC(None, screen_dc);
        let body_h = (calc.bottom - calc.top).max(20);
        let height = (56 + body_h + 24 + 34 + 24).clamp(180, 640);

        let class = w!("UDP2CAL_DriverMessage");
        let wc = WNDCLASSW {
            lpszClassName: class,
            lpfnWndProc: Some(msg_wndproc),
            hInstance: instance.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            ..Default::default()
        };
        RegisterClassW(&wc);

        let title_w = wide(title);
        let screen_w = GetSystemMetrics(SM_CXSCREEN);
        let screen_h = GetSystemMetrics(SM_CYSCREEN);
        let Ok(hwnd) = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            class,
            PCWSTR::from_raw(title_w.as_ptr()),
            WS_POPUP | WS_VISIBLE,
            (screen_w - width) / 2,
            (screen_h - height) / 3,
            width,
            height,
            None,
            None,
            Some(instance.into()),
            None,
        ) else {
            return fallback(title, body);
        };

        let button = RECT {
            left: width - 24 - 104,
            top: height - 24 - 34,
            right: width - 24,
            bottom: height - 24,
        };
        MSG.with(|slot| {
            *slot.borrow_mut() = Some(MsgState {
                title: title.to_string(),
                body: body.to_string(),
                button,
                width,
                height,
                ok,
            })
        });
        GDI.with(|slot| *slot.borrow_mut() = Some(gdi));

        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
        let mut msg = std::mem::zeroed();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

fn fallback(title: &str, body: &str) {
    use windows::Win32::UI::WindowsAndMessaging::{
        MB_ICONINFORMATION, MB_OK, MessageBoxW,
    };
    let title_w = wide(title);
    let body_w = wide(body);
    unsafe {
        MessageBoxW(
            None,
            PCWSTR::from_raw(body_w.as_ptr()),
            PCWSTR::from_raw(title_w.as_ptr()),
            MB_OK | MB_ICONINFORMATION,
        );
    }
}

unsafe extern "system" fn msg_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_PAINT => {
            unsafe { paint_msg(hwnd) };
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let x = (lparam.0 & 0xFFFF) as u16 as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as u16 as i16 as i32;
            let hit = MSG.with(|slot| {
                slot.borrow()
                    .as_ref()
                    .is_some_and(|state| x >= state.button.left && x < state.button.right
                        && y >= state.button.top && y < state.button.bottom)
            });
            if hit {
                let _ = unsafe { DestroyWindow(hwnd) };
            }
            LRESULT(0)
        }
        WM_KEYDOWN => {
            if wparam.0 == VK_RETURN.0 as usize || wparam.0 == VK_ESCAPE.0 as usize {
                let _ = unsafe { DestroyWindow(hwnd) };
            }
            LRESULT(0)
        }
        WM_NCHITTEST => {
            // ⚠ WM_NCHITTEST 的 lParam 是**屏幕坐标**，而 button 是客户区矩形。
            // 不换算成客户区，按钮就永远命中不了，点击全被当成拖动 → 关不掉。
            let mut point = windows::Win32::Foundation::POINT {
                x: (lparam.0 & 0xFFFF) as u16 as i16 as i32,
                y: ((lparam.0 >> 16) & 0xFFFF) as u16 as i16 as i32,
            };
            let _ = unsafe { ScreenToClient(hwnd, &mut point) };
            let (x, y) = (point.x, point.y);
            let on_button = MSG.with(|slot| {
                slot.borrow().as_ref().is_some_and(|state| {
                    x >= state.button.left
                        && x < state.button.right
                        && y >= state.button.top
                        && y < state.button.bottom
                })
            });
            // 按钮区域保持客户区（否则点不动），其余部分当标题栏拖
            LRESULT(if on_button { HTCLIENT as isize } else { HTCAPTION as isize })
        }
        WM_CLOSE => {
            let _ = unsafe { DestroyWindow(hwnd) };
            LRESULT(0)
        }
        WM_DESTROY => {
            MSG.with(|slot| *slot.borrow_mut() = None);
            GDI.with(|slot| *slot.borrow_mut() = None);
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

unsafe fn paint_msg(hwnd: HWND) {
    let mut ps = PAINTSTRUCT::default();
    let hdc = unsafe { BeginPaint(hwnd, &mut ps) };
    let gdi = GDI.with(|slot| slot.borrow_mut().take());
    let Some(gdi) = gdi else { return };
    let state = MSG.with(|slot| {
        slot.borrow()
            .as_ref()
            .map(|s| (s.title.clone(), s.body.clone(), s.button, s.width, s.height, s.ok))
    });
    let Some((title, body, button, width, height, ok)) = state else {
        GDI.with(|slot| *slot.borrow_mut() = Some(gdi));
        let _ = unsafe { EndPaint(hwnd, &ps) };
        return;
    };
    unsafe {
        let client = RECT {
            left: 0,
            top: 0,
            right: width,
            bottom: height,
        };
        let _ = FillRect(hdc, &client, gdi.bg);
        for edge in [
            RECT { left: 0, top: 0, right: width, bottom: 1 },
            RECT { left: 0, top: height - 1, right: width, bottom: height },
            RECT { left: 0, top: 0, right: 1, bottom: height },
            RECT { left: width - 1, top: 0, right: width, bottom: height },
        ] {
            let _ = FillRect(hdc, &edge, gdi.border);
        }
        let _ = SetBkMode(hdc, TRANSPARENT);

        // 标题
        let _ = SelectObject(hdc, gdi.title_font.into());
        let _ = SetTextColor(hdc, windows::Win32::Foundation::COLORREF(TEXT));
        let mut title_w = wide(&title);
        let mut rect = RECT { left: 24, top: 20, right: width - 24, bottom: 20 + 26 };
        let _ = DrawTextW(hdc, &mut title_w, &mut rect, DT_LEFT | DT_SINGLELINE);

        // 正文（自动换行）
        let _ = SelectObject(hdc, gdi.body_font.into());
        let _ = SetTextColor(hdc, windows::Win32::Foundation::COLORREF(TEXT));
        let mut body_w = wide(&body);
        let mut rect = RECT {
            left: 24,
            top: 56,
            right: width - 24,
            bottom: button.top - 16,
        };
        let _ = DrawTextW(hdc, &mut body_w, &mut rect, DT_LEFT | DT_WORDBREAK);

        // 「确定」按钮：成功用强调色，需要用户动手用红色
        let tint = if ok { ACCENT } else { RED };
        let _ = FillRect(hdc, &button, gdi.track);
        let inner = RECT { left: button.left + 1, top: button.top + 1, right: button.right - 1, bottom: button.top + 2 };
        let tint_brush = CreateSolidBrush(windows::Win32::Foundation::COLORREF(tint));
        let _ = FillRect(hdc, &inner, tint_brush);
        let _ = DeleteObject(tint_brush.into());
        let _ = SetTextColor(hdc, windows::Win32::Foundation::COLORREF(tint));
        let mut ok_w = wide(&crate::i18n::t("drv.ok"));
        let mut rect = RECT { left: button.left, top: button.top, right: button.right, bottom: button.bottom };
        let _ = DrawTextW(hdc, &mut ok_w, &mut rect, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
    }
    GDI.with(|slot| *slot.borrow_mut() = Some(gdi));
    let _ = unsafe { EndPaint(hwnd, &ps) };
}
