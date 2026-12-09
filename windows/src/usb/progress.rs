//! 提权子进程的进度窗：一个原生窗口 + 一个进度条。
//!
//! 为什么不用 MessageBox 序列：用户得连着点好几次"确定"，中途根本不知道在干什么。
//! 为什么不用 iced 的窗口：驱动操作发生在**另一个提权进程**里，主进程的 UI
//! 可能正被隐藏（托盘常驻），弹窗必须跟着真正干活的那个进程走。
//!
//! 纯 Win32，不引依赖；创建失败就返回 None，调用方退化成"只有结果弹框"。

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::{COLOR_WINDOW, DEFAULT_GUI_FONT, GetStockObject, HBRUSH, UpdateWindow};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, HMENU, PM_REMOVE,
    PeekMessageW, RegisterClassW, SW_SHOW, SendMessageW, SetWindowTextW, ShowWindow,
    TranslateMessage, WM_SETFONT, WM_USER, WNDCLASSW, WS_CAPTION, WS_CHILD, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_POPUP, WS_VISIBLE,
};
use windows::core::{PCWSTR, w};

/// 进度条的 Win32 消息（commctrl.h 的稳定数值，避免依赖具体 crate 导出）
const PBM_SETRANGE32: u32 = WM_USER + 6;
const PBM_SETPOS: u32 = WM_USER + 2;

const WIDTH: i32 = 460;
const HEIGHT: i32 = 132;

pub(crate) struct ProgressWindow {
    hwnd: HWND,
    label: HWND,
    bar: HWND,
    total: usize,
}

impl ProgressWindow {
    /// 建窗并立即显示；任何一步失败都返回 None（调用方不再尝试第二次）。
    pub(crate) fn show(title: &str, text: &str, total: usize) -> Option<Self> {
        unsafe {
            let instance = GetModuleHandleW(None).ok()?;
            let class = w!("UDP2CAL_DriverProgress");
            let wc = WNDCLASSW {
                lpszClassName: class,
                lpfnWndProc: Some(wndproc),
                hInstance: instance.into(),
                hbrBackground: HBRUSH(std::ptr::without_provenance_mut(COLOR_WINDOW.0 as usize + 1)),
                ..Default::default()
            };
            // 已注册过就失败（第二次安装），无所谓：继续建窗即可
            RegisterClassW(&wc);

            let title_w = wide(title);
            let hwnd = CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
                class,
                PCWSTR::from_raw(title_w.as_ptr()),
                // 有标题栏（可拖动、看得见是哪个程序），但不给关闭按钮：
                // 工作没做完之前关掉只会留下半删状态
                WS_POPUP | WS_CAPTION,
                // 居中偏上：不要盖住 UAC 提示与设备管理器
                (1280 - WIDTH) / 2,
                220,
                WIDTH,
                HEIGHT,
                None,
                None,
                Some(instance.into()),
                None,
            )
            .ok()?;

            let font = GetStockObject(DEFAULT_GUI_FONT);
            let text_w = wide(text);
            let label = CreateWindowExW(
                Default::default(),
                w!("STATIC"),
                PCWSTR::from_raw(text_w.as_ptr()),
                WS_CHILD | WS_VISIBLE,
                16,
                16,
                WIDTH - 32,
                56,
                Some(hwnd),
                None,
                Some(instance.into()),
                None,
            )
            .ok()?;
            let bar = CreateWindowExW(
                Default::default(),
                w!("msctls_progress32"),
                PCWSTR::null(),
                WS_CHILD | WS_VISIBLE,
                16,
                82,
                WIDTH - 32,
                22,
                Some(hwnd),
                Some(HMENU(std::ptr::without_provenance_mut(1))),
                Some(instance.into()),
                None,
            )
            .ok()?;
            for control in [label, bar] {
                SendMessageW(control, WM_SETFONT, Some(WPARAM(font.0 as usize)), Some(LPARAM(1)));
            }

            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = UpdateWindow(hwnd);
            let window = Self {
                hwnd,
                label,
                bar,
                total: total.max(1),
            };
            SendMessageW(
                window.bar,
                PBM_SETRANGE32,
                Some(WPARAM(0)),
                Some(LPARAM((window.total as isize) << 16)),
            );
            window.pump();
            Some(window)
        }
    }

    /// 更新一行文字 + 进度；`total` 变大时重新设置范围。
    pub(crate) fn update(&mut self, done: usize, total: usize, text: &str) {
        let total = total.max(1);
        if total != self.total {
            self.total = total;
            unsafe {
                SendMessageW(
                    self.bar,
                    PBM_SETRANGE32,
                    Some(WPARAM(0)),
                    Some(LPARAM((total as isize) << 16)),
                );
            }
        }
        let text_w = wide(text);
        unsafe {
            let _ = SetWindowTextW(self.label, PCWSTR::from_raw(text_w.as_ptr()));
            SendMessageW(
                self.bar,
                PBM_SETPOS,
                Some(WPARAM(done.min(self.total))),
                Some(LPARAM(0)),
            );
        }
        self.pump();
    }

    /// 处理掉挂起的窗口消息：工作跑在本线程，不泵消息窗口就会"未响应"。
    fn pump(&self) {
        unsafe {
            let mut msg = std::mem::zeroed();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }
}

impl Drop for ProgressWindow {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// 只处理关闭请求：工作没做完之前不许关（没有关闭按钮，但 Alt+F4 仍在）。
unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    const WM_CLOSE: u32 = 0x0010;
    if msg == WM_CLOSE {
        return LRESULT(0);
    }
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}
#[cfg(test)]
mod smoke {
    /// 建窗 → 更新 → 销毁：只验证 Win32 调用序列不崩。
    /// 测试进程没有桌面时 `show` 返回 None（不 panic），因此不强断言。
    #[test]
    fn progress_window_lifecycle() {
        let mut window = super::ProgressWindow::show("UDP2CAL — 测试", "准备中…", 4);
        if let Some(window) = window.as_mut() {
            window.update(2, 4, "绑定 2d95:6012 MI_00…");
            std::thread::sleep(std::time::Duration::from_millis(200));
            window.update(4, 4, "完成");
        } else {
            println!("进度窗创建失败（无桌面？）——调用方会退化成只有结果弹框");
        }
        drop(window);
        println!("lifecycle ok");
    }
}