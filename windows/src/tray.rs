//! 系统托盘、图标与单实例窗口激活。

use crate::app::Message;
use crate::i18n;
use crate::logf;
use iced::futures::SinkExt;
use std::sync::OnceLock;
// 预期延迟档位（ms），直接派生自协议常量，与 Android 高级设置 → 采集设置保持一致。
use crate::protocol::rtp::WATER_TARGET_STEPS_MS;
use windows::Win32::Foundation::{CloseHandle, HANDLE, HLOCAL, LocalFree, WAIT_OBJECT_0};
use windows::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows::Win32::Security::{
    GetTokenInformation, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER,
    TokenUser,
};
use windows::Win32::System::Threading::{
    CreateEventW, EVENT_MODIFY_STATE, GetCurrentProcess, INFINITE, OpenEventW, OpenProcessToken,
    SYNCHRONIZATION_ACCESS_RIGHTS, SetEvent, WaitForSingleObject,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, FindWindowW, GetWindowThreadProcessId, SW_RESTORE,
    SetForegroundWindow, ShowWindow,
};
use windows::core::{BOOL, PCWSTR, PWSTR};

// ==========================================
// 图标加载 (编译期嵌入 icon.png)
// ==========================================
pub(crate) fn load_icon_rgba() -> (Vec<u8>, u32, u32) {
    static ICON_PNG: &[u8] = include_bytes!("../../icon.png");
    if let Ok(img) = image::load_from_memory(ICON_PNG) {
        let rgba = img.into_rgba8();
        let (w, h) = rgba.dimensions();
        (rgba.into_raw(), w, h)
    } else {
        // 回退：生成 32x32 绿色圆点
        let width = 32u32;
        let height = 32u32;
        let mut rgba = Vec::with_capacity((width * height * 4) as usize);
        for y in 0..height {
            for x in 0..width {
                let dx = x as f32 - 15.5;
                let dy = y as f32 - 15.5;
                let dist = (dx * dx + dy * dy).sqrt();
                if dist < 14.0 {
                    rgba.extend_from_slice(&[0, 204, 115, 255]);
                } else if dist < 15.0 {
                    rgba.extend_from_slice(&[0, 204, 115, 128]);
                } else {
                    rgba.extend_from_slice(&[0, 0, 0, 0]);
                }
            }
        }
        (rgba, width, height)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum TrayCommand {
    Restore,
    Quit,
    SetWaterTarget(u32),
    SetLanguage(String),
}

// 菜单事件在创建菜单的线程消息泵里派发，因此托盘对象按线程保存。
thread_local! {
    /// 托盘对象唯一所有者：只能在创建它的线程上操作。语言/水位切换时用它
    /// 重建菜单，由实际生效的状态重新生成勾选态（不依赖 muda 点击时的临时
    /// 翻转）；事件循环结束后由 `shutdown_tray()` 取走并 drop，触发平台
    /// `Drop`（`NIM_DELETE`/`DestroyWindow`）。
    static TRAY_ICON: std::cell::RefCell<Option<tray_icon::TrayIcon>> =
        const { std::cell::RefCell::new(None) };
}

static TRAY_COMMANDS: OnceLock<
    tokio::sync::Mutex<tokio::sync::mpsc::UnboundedReceiver<TrayCommand>>,
> = OnceLock::new();

/// 发送托盘命令。使用无界队列：用户点击频率极低，但 Quit/Restore 等一次性
/// 命令绝不能因容量满被 `try_send` 静默丢弃——发送本身不会阻塞托盘线程。
fn send_tray_command(
    sender: &tokio::sync::mpsc::UnboundedSender<TrayCommand>,
    command: TrayCommand,
) -> bool {
    sender.send(command).is_ok()
}

/// 把菜单事件 id 解析为托盘命令；未知/非本程序菜单项返回 None。
fn parse_menu_command(id: &str) -> Option<TrayCommand> {
    if id == "quit" {
        Some(TrayCommand::Quit)
    } else if let Some(ms) = id
        .strip_prefix("water-")
        .and_then(|s| s.parse::<u32>().ok())
    {
        Some(TrayCommand::SetWaterTarget(ms))
    } else if id == "lang-system" {
        Some(TrayCommand::SetLanguage(String::new()))
    } else {
        id.strip_prefix("lang-")
            .map(|code| TrayCommand::SetLanguage(code.to_string()))
    }
}

/// 创建系统托盘并成为其唯一所有者。失败（explorer 未就绪、远程会话、资源
/// 不足）返回 false，由调用方降级为"关窗即退出"，绝不能 panic：发布版没有
/// 控制台，panic 的表现就是"双击图标毫无反应"。
pub(crate) fn install_tray(
    icon_rgba: Vec<u8>,
    width: u32,
    height: u32,
    water_target_ms: u32,
    language: &str,
) -> bool {
    let (sender, receiver) = tokio::sync::mpsc::unbounded_channel();
    let _ = TRAY_COMMANDS.set(tokio::sync::Mutex::new(receiver));

    let restore_sender = sender.clone();
    tray_icon::TrayIconEvent::set_event_handler(Some(move |event| {
        if matches!(event, tray_icon::TrayIconEvent::DoubleClick { .. }) {
            let _ = send_tray_command(&restore_sender, TrayCommand::Restore);
        }
    }));
    tray_icon::menu::MenuEvent::set_event_handler(Some(std::sync::Arc::new(
        move |event: tray_icon::menu::MenuEvent| {
            // 不在这里翻转 CheckMenuItem：muda 点击时已自动切换，
            // 勾选态改由应用成功生效后经 refresh_menu 按真实状态重建。
            if let Some(command) = parse_menu_command(&event.id.0) {
                let _ = send_tray_command(&sender, command);
            }
        },
    )));

    let menu = build_menu(water_target_ms, language);

    let tray_icon_img = match tray_icon::Icon::from_rgba(icon_rgba, width, height) {
        Ok(icon) => icon,
        Err(e) => {
            logf!("[Tray] 图标构造失败: {e}");
            return false;
        }
    };
    match tray_icon::TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        .with_tooltip("UDP2CAL")
        .with_icon(tray_icon_img)
        .with_menu_on_left_click(false)
        .build()
    {
        Ok(tray) => {
            TRAY_ICON.with(|slot| *slot.borrow_mut() = Some(tray));
            true
        }
        Err(e) => {
            logf!("[Tray] 托盘创建失败: {e}");
            false
        }
    }
}

/// 主线程在事件循环结束后（无论正常退出还是出错）取走并释放托盘对象，
/// 触发平台 `Drop`（`NIM_DELETE`/`DestroyWindow`）。空槽位或重复调用安全。
pub(crate) fn shutdown_tray() {
    TRAY_ICON.with(|slot| {
        let taken = slot.borrow_mut().take();
        drop(taken);
    });
}

/// 返回距离目标最近的档位下标；距离并列时取靠前的较小档位（与 Android
/// `minByOrNull { abs }` 的遍历顺序一致）。
fn nearest_step_index(target_ms: u32, steps: &[u32]) -> usize {
    let mut best = 0usize;
    let mut best_dist = u32::MAX;
    for (index, &step) in steps.iter().enumerate() {
        let dist = target_ms.abs_diff(step);
        if dist < best_dist {
            best = index;
            best_dist = dist;
        }
    }
    best
}

fn build_menu(water_target_ms: u32, language: &str) -> tray_icon::menu::Menu {
    let selected = WATER_TARGET_STEPS_MS
        .get(nearest_step_index(water_target_ms, &WATER_TARGET_STEPS_MS))
        .copied();
    let tray_menu = tray_icon::menu::Menu::new();
    let delay_menu = tray_icon::menu::Submenu::with_id(
        "water-target-menu",
        i18n::t("menu.expected_latency"),
        true,
    );
    for ms in WATER_TARGET_STEPS_MS {
        let item = tray_icon::menu::CheckMenuItem::with_id(
            format!("water-{ms}"),
            format!("{ms}{}", i18n::t("unit.ms")),
            true,
            Some(ms) == selected,
            None,
        );
        let _ = delay_menu.append(&item);
    }
    let _ = tray_menu.append(&delay_menu);

    let language_menu =
        tray_icon::menu::Submenu::with_id("language-menu", i18n::t("menu.language"), true);
    let system_item = tray_icon::menu::CheckMenuItem::with_id(
        "lang-system",
        i18n::t("menu.system"),
        true,
        language.is_empty(),
        None,
    );
    let _ = language_menu.append(&system_item);
    let active = i18n::active_code();
    let explicit = !language.is_empty();
    for (code, name) in i18n::available() {
        let item = tray_icon::menu::CheckMenuItem::with_id(
            format!("lang-{code}"),
            name,
            true,
            explicit && active == code,
            None,
        );
        let _ = language_menu.append(&item);
    }
    let _ = tray_menu.append(&language_menu);

    let quit_item = tray_icon::menu::MenuItemBuilder::new()
        .id("quit".into())
        .text(i18n::t("menu.quit"))
        .enabled(true)
        .build();
    let _ = tray_menu.append(&quit_item);
    tray_menu
}

/// 语言/水位切换后按生效状态重建托盘菜单。托盘对象绑定在创建线程上；若当前
/// 线程没有它（理论上不会发生），主窗口仍会更新，菜单在下一次启动时使用新配置。
pub(crate) fn refresh_menu(water_target_ms: u32, language: &str) {
    let menu = build_menu(water_target_ms, language);
    TRAY_ICON.with(|slot| match slot.try_borrow() {
        Ok(slot) => match slot.as_ref() {
            Some(tray) => tray.set_menu(Some(Box::new(menu))),
            None => logf!("[Tray] 菜单刷新跳过：托盘尚未创建"),
        },
        Err(_) => logf!("[Tray] 菜单刷新跳过：托盘状态被占用"),
    });
}

/// 单实例兜底：仅当唤醒事件信号通道不可用（运行中的是旧版本/事件缺失）时，
/// 按窗口标题直接激活已运行的实例。裸 `ShowWindow` 不会同步 winit 可见性
/// 状态，可能导致之后点"X"关不掉，故正常路径不使用它。
pub(crate) fn focus_existing_window(title: &str) {
    let wide: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: `wide` 以 0 结尾，指针在调用期间有效；FindWindowW 失败时返回
    // Err，不产生悬垂引用。
    unsafe {
        if let Ok(hwnd) = FindWindowW(PCWSTR::null(), PCWSTR::from_raw(wide.as_ptr())) {
            let _ = ShowWindow(hwnd, SW_RESTORE);
            let _ = SetForegroundWindow(hwnd);
        }
    }
}

// ==========================================
// 单实例唤醒：重复启动通过命名事件请求已运行实例弹出窗口
//
// 不能由第二个实例直接 ShowWindow 裸激活：winit 记录的可见性标志不会
// 同步，之后点标题栏"X"时 set_mode(Hidden) 因 diff 为空而不执行隐藏，
// 窗口关不掉（只能靠托盘双击把 iced 的状态同步回来）。正确的路径是
// 已运行实例在自己的事件循环里弹出窗口——与托盘双击完全一致。
// ==========================================

/// 唤醒事件名（本地命名空间，按登录会话隔离）
const SHOW_EVENT_NAME: &str = "UDP2CAL_ShowWindow_Event";

/// 事件对象的 SYNCHRONIZE(0x00100000) 位；windows crate 未在 Threading 模块
/// 暴露该常量（只在 Storage::FileSystem 有 FILE_ACCESS_RIGHTS 版本），本地定义。
const SYNCHRONIZE_ACCESS: u32 = 0x0010_0000;

/// `HANDLE`（内含裸指针）不实现 `Send/Sync`，但内核对象句柄本身可跨线程使用；
/// 这里的句柄只在创建后只读共享，包装以放进静态存储。
#[derive(Clone, Copy)]
struct SharedHandle(HANDLE);
unsafe impl Send for SharedHandle {}
unsafe impl Sync for SharedHandle {}

impl SharedHandle {
    /// 无限期等待事件触发。内核对象句柄跨线程等待是安全的（等待方只是
    /// 引用对象，不要求归属线程）；闭包经由此方法整体捕获，避免因
    /// 字段级捕获（RFC 2229）把非 Send 的 `HANDLE` 直接搬进线程。
    fn wait_forever(self) -> bool {
        let result = unsafe { WaitForSingleObject(self.0, INFINITE) };
        if result == WAIT_OBJECT_0 {
            true
        } else {
            logf!("[IPC] 唤醒事件等待失败或返回意外状态: {result:?}");
            false
        }
    }
}

static SHOW_EVENT: OnceLock<SharedHandle> = OnceLock::new();

/// 创建供后续实例发信号的自动复位命名事件，句柄泄漏到进程结束
/// （与单实例锁同生命周期，无需关闭）。
///
/// 显式构造安全描述符：DACL 只授权当前用户 SID `EVENT_MODIFY_STATE|SYNCHRONIZE`
/// （`0x00100002`，不依赖 `SYNCHRONIZE` 常量是否在 Threading 模块暴露），并附加
/// 低完整性标签 `S:(ML;;NW;;;LW)`（no-write-up，允许中/高完整性进程写入）。
/// 这样即使首实例以高完整性（管理员）创建事件、第二实例是中完整性（普通权限），
/// 第二实例经 `OpenEventW` + `SetEvent` 仍能唤醒窗口；而在互斥锁返回
/// `ERROR_ACCESS_DENIED` 的场景下，默认 DACL 会因高完整性标签拒绝写入，迫使
/// 回退到裸 `ShowWindow`（重现"X 关不掉"）。
///
/// 创建失败只留日志：第二个实例将回退到旧的直接激活路径，功能不受影响。
pub(crate) fn create_show_request_event() {
    if SHOW_EVENT.get().is_some() {
        return;
    }
    match create_named_show_event(SHOW_EVENT_NAME) {
        Ok(handle) => {
            let _ = SHOW_EVENT.set(SharedHandle(handle));
        }
        Err(e) => logf!("[IPC] 唤醒事件创建失败: {e}"),
    }
}

/// 构造唤醒事件的安全描述符：DACL 授权当前用户 `EVENT_MODIFY_STATE|SYNCHRONIZE`
/// 并附加低完整性标签（no-write-up）。返回的 PSECURITY_DESCRIPTOR 归调用方，
/// 需经 `LocalFree` 释放（`HLOCAL`）。
fn low_integrity_user_sd() -> Result<PSECURITY_DESCRIPTOR, String> {
    // SAFETY: 所有 Win32 指针都在调用期间有效；token 经守卫关闭，SID 字符串与
    // 返回的 SD 分别由 LocalFree 释放（SD 由调用方释放）。
    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token)
            .map_err(|e| format!("OpenProcessToken 失败: {e}"))?;

        struct TokenGuard(HANDLE);
        impl Drop for TokenGuard {
            fn drop(&mut self) {
                unsafe {
                    let _ = CloseHandle(self.0);
                }
            }
        }
        let token = TokenGuard(token);

        // 先查 TokenUser 所需长度：缓冲区不足时 GetTokenInformation 返回错误并
        // 把所需字节数写入 needed。
        let mut needed = 0u32;
        let _ = GetTokenInformation(token.0, TokenUser, None, 0, &mut needed);
        if needed == 0 {
            return Err(format!(
                "GetTokenInformation 查询长度失败: {}",
                windows::core::Error::from_thread()
            ));
        }
        // 用 usize 缓冲保证满足 TOKEN_USER 指针对齐要求。
        let mut buf = vec![0usize; (needed as usize).div_ceil(std::mem::size_of::<usize>())];
        GetTokenInformation(
            token.0,
            TokenUser,
            Some(buf.as_mut_ptr().cast()),
            needed,
            &mut needed,
        )
        .map_err(|e| format!("GetTokenInformation(TokenUser) 失败: {e}"))?;
        // SAFETY: 上面的调用成功后缓冲区包含有效 TOKEN_USER（长度与对齐均满足）。
        let user = &*(buf.as_ptr() as *const TOKEN_USER);

        let mut sid_w = PWSTR::null();
        ConvertSidToStringSidW(user.User.Sid, &mut sid_w)
            .map_err(|e| format!("ConvertSidToStringSidW 失败: {e}"))?;
        let sid_result = sid_w.to_string();
        let _ = LocalFree(Some(HLOCAL(sid_w.0.cast())));
        let sid = sid_result.map_err(|e| format!("SID 字符串不是合法 UTF-16: {e}"))?;

        let sddl: Vec<u16> = format!("D:(A;;0x00100002;;;{sid})S:(ML;;NW;;;LW)")
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let mut sd = PSECURITY_DESCRIPTOR::default();
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            PCWSTR::from_raw(sddl.as_ptr()),
            SDDL_REVISION_1,
            &mut sd,
            None,
        )
        .map_err(|e| format!("ConvertStringSecurityDescriptorToSecurityDescriptorW 失败: {e}"))?;
        Ok(sd)
    }
}

fn create_named_show_event(name: &str) -> windows::core::Result<HANDLE> {
    // SAFETY: `wide` 以 0 结尾，指针在调用期间有效；返回的句柄归调用方。
    unsafe {
        let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
        match low_integrity_user_sd() {
            Ok(sd) => {
                let sa = SECURITY_ATTRIBUTES {
                    nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
                    lpSecurityDescriptor: sd.0,
                    bInheritHandle: BOOL(0),
                };
                let created =
                    CreateEventW(Some(&sa), false, false, PCWSTR::from_raw(wide.as_ptr()));
                // CreateEventW 返回时安全描述符已被复制到内核对象，可立即释放。
                let _ = LocalFree(Some(HLOCAL(sd.0)));
                created
            }
            Err(e) => {
                logf!("[IPC] 构造唤醒事件安全描述符失败，回退默认 DACL: {e}");
                CreateEventW(None, false, false, PCWSTR::from_raw(wide.as_ptr()))
            }
        }
    }
}

/// 第二个实例调用：请求运行中的实例弹出主窗口。
///
/// 顺序关键：先 `AllowSetForegroundWindow` 让渡前台权限（本实例刚被用户
/// 启动、持有该权限；运行中的实例是后台进程，没有让渡就抢不到前台），
/// 再 SetEvent。返回 false 表示信号通道不可用（运行中的是旧版本、
/// 或事件未创建），调用方应回退到旧的直接激活路径。
pub(crate) fn signal_show_request() -> bool {
    unsafe {
        let wide: Vec<u16> = "UDP2CAL".encode_utf16().chain(std::iter::once(0)).collect();
        if let Ok(hwnd) = FindWindowW(PCWSTR::null(), PCWSTR::from_raw(wide.as_ptr())) {
            let mut pid = 0;
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            if pid != 0 {
                let _ = AllowSetForegroundWindow(pid);
            }
        }
        let name: Vec<u16> = SHOW_EVENT_NAME
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let Ok(event) = OpenEventW(
            SYNCHRONIZATION_ACCESS_RIGHTS(EVENT_MODIFY_STATE.0 | SYNCHRONIZE_ACCESS),
            false,
            PCWSTR::from_raw(name.as_ptr()),
        ) else {
            return false;
        };
        let signaled = SetEvent(event).is_ok();
        let _ = CloseHandle(event);
        signaled
    }
}

/// 订阅唤醒事件：第二个实例要求弹出窗口时，经 iced 事件循环处理
/// （解除最小化 + 同步可见性 + 聚焦，见 `Message::ShowWindow` 处理器）。
///
/// ⚠ 等待必须放在普通 `std::thread` 上，不能用 `tokio::task::spawn_blocking`：
/// iced 退出时 drop 内部的 tokio Runtime，而 Runtime 的 drop 会无限期等待
/// 所有 blocking 池任务结束——一个永远等在 `WaitForSingleObject(INFINITE)`
/// 上的任务会让整个进程退出卡死（表现为托盘"退出"无效、程序无响应）。
/// 普通线程不参与 tokio 生命周期，进程结束时随之终结。
///
/// ⚠ 两级通道都用**背压式**发送（`blocking_send` / `Sink::send`），绝不能
/// 用 `try_send` 遇错即退：iced 的订阅追踪器不会重建已结束的同 id 流，
/// 通道满（UI 忙时连续多次双开）就会让唤起功能对本次运行永久静默失效。
/// 这里堵一下只会阻塞等事件的线程，事件本身是自动复位的，不丢信号。
pub(crate) fn show_request_stream() -> impl iced::futures::Stream<Item = Message> {
    iced::stream::channel(
        4,
        |mut output: iced::futures::channel::mpsc::Sender<Message>| async move {
            let Some(handle) = SHOW_EVENT.get().copied() else {
                return;
            };
            let (sender, mut receiver) = tokio::sync::mpsc::channel::<()>(4);
            if let Err(e) = std::thread::Builder::new()
                .name("udp2cal-show-request".into())
                .spawn(move || {
                    loop {
                        if !handle.wait_forever() {
                            break;
                        }
                        // iced 退出、接收端断开后线程在此退出；否则阻塞到
                        // 订阅端腾出槽位（背压），不丢信号。
                        if sender.blocking_send(()).is_err() {
                            break;
                        }
                    }
                })
            {
                logf!("[IPC] 唤醒等待线程启动失败: {e}");
                return;
            }
            while let Some(()) = receiver.recv().await {
                if output.send(Message::ShowWindow).await.is_err() {
                    break;
                }
            }
        },
    )
}

pub(crate) fn tray_event_stream() -> impl iced::futures::Stream<Item = Message> {
    iced::stream::channel(
        10,
        |mut output: iced::futures::channel::mpsc::Sender<Message>| async move {
            let Some(commands) = TRAY_COMMANDS.get() else {
                return;
            };
            let mut commands = commands.lock().await;
            while let Some(command) = commands.recv().await {
                let message = match command {
                    // 恢复只经 iced 的 Message::ShowWindow：同步 winit 的可见性/
                    // 最小化状态，避免裸 ShowWindow 后点"X"隐藏失效。
                    TrayCommand::Restore => Message::ShowWindow,
                    TrayCommand::Quit => Message::Quit,
                    TrayCommand::SetWaterTarget(ms) => Message::SetWaterTarget(ms),
                    TrayCommand::SetLanguage(code) => Message::SetLanguage(code),
                };
                // 背压等待而不是 try_send：通道满时丢弃会让 Quit/Restore 等
                // 一次性命令永久静默失效。等待只阻塞本订阅任务，不阻塞 UI
                // 或托盘线程（托盘侧是无界命令队列）。
                if output.send(message).await.is_err() {
                    break;
                }
            }
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menu_event_ids_map_to_commands() {
        assert_eq!(parse_menu_command("quit"), Some(TrayCommand::Quit));
        assert_eq!(
            parse_menu_command("lang-system"),
            Some(TrayCommand::SetLanguage(String::new()))
        );
        assert_eq!(
            parse_menu_command("lang-zh-CN"),
            Some(TrayCommand::SetLanguage("zh-CN".to_string()))
        );
        assert_eq!(
            parse_menu_command("water-120"),
            Some(TrayCommand::SetWaterTarget(120))
        );
        assert_eq!(parse_menu_command("water-abc"), None);
        assert_eq!(parse_menu_command("other"), None);
    }

    /// 命令队列必须无界/不丢：连续积压超过旧容量 16 后 Quit 仍能送达。
    #[test]
    fn tray_commands_are_not_dropped_when_queue_backs_up() {
        let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel::<TrayCommand>();
        for ms in 0..64u32 {
            assert!(send_tray_command(&sender, TrayCommand::SetWaterTarget(ms)));
        }
        assert!(send_tray_command(&sender, TrayCommand::Quit));
        for ms in 0..64u32 {
            assert_eq!(receiver.try_recv(), Ok(TrayCommand::SetWaterTarget(ms)));
        }
        assert_eq!(receiver.try_recv(), Ok(TrayCommand::Quit));
        assert!(receiver.try_recv().is_err());
    }

    /// 单实例唤醒事件必须可被后续实例打开并触发（显式 DACL 授权当前用户）。
    /// 用独立测试名，避免与正在运行的本程序事件冲突。
    #[test]
    fn show_event_is_openable_and_signalable() {
        let name = format!("UDP2CAL_ShowWindow_Event_test_{}", std::process::id());
        let handle = create_named_show_event(&name).expect("创建唤醒事件失败");
        unsafe {
            let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
            let opened = OpenEventW(
                SYNCHRONIZATION_ACCESS_RIGHTS(EVENT_MODIFY_STATE.0 | SYNCHRONIZE_ACCESS),
                false,
                PCWSTR::from_raw(wide.as_ptr()),
            )
            .expect("打开唤醒事件失败（访问权限过窄）");
            SetEvent(opened).expect("触发唤醒事件失败");
            let _ = CloseHandle(opened);
            // 测试自建自管的句柄，用完关闭（真实路径的句柄故意泄漏）。
            let _ = CloseHandle(handle);
        }
    }

    /// 显式安全描述符能对当前用户构造成功（非空 SD），且用该 SD 创建的独立命名
    /// 事件可被 `EVENT_MODIFY_STATE|SYNCHRONIZE` 打开并触发。真实跨完整性
    /// （管理员高完整性首实例 → 普通权限中完整性第二实例）无法在单测中制造，
    /// 此处仅验证 SDDL/安全描述符与句柄往返。
    #[test]
    fn show_event_security_descriptor_builds_for_current_user() {
        let sd = low_integrity_user_sd().expect("构造唤醒事件安全描述符失败");
        assert!(!sd.0.is_null(), "安全描述符不应为空");
        let name = format!("UDP2CAL_ShowWindow_Event_sd_test_{}", std::process::id());
        let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            let sa = SECURITY_ATTRIBUTES {
                nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: sd.0,
                bInheritHandle: BOOL(0),
            };
            let handle = CreateEventW(Some(&sa), false, false, PCWSTR::from_raw(wide.as_ptr()))
                .expect("用显式安全描述符创建事件失败");
            // 安全描述符已被复制进内核对象，立即释放分配。
            let _ = LocalFree(Some(HLOCAL(sd.0)));
            let opened = OpenEventW(
                SYNCHRONIZATION_ACCESS_RIGHTS(EVENT_MODIFY_STATE.0 | SYNCHRONIZE_ACCESS),
                false,
                PCWSTR::from_raw(wide.as_ptr()),
            )
            .expect("打开显式 SD 创建的事件失败（DACL 未授权当前用户或权限位）");
            SetEvent(opened).expect("触发显式 SD 创建的事件失败");
            let _ = CloseHandle(opened);
            let _ = CloseHandle(handle);
        }
    }

    /// 无效句柄的 WAIT_FAILED 必须停止订阅线程，不能被当作事件触发反复发送恢复命令。
    #[test]
    fn failed_show_event_wait_is_not_treated_as_signal() {
        assert!(!SharedHandle(HANDLE::default()).wait_forever());
    }

    /// 最近档位：并列取靠前较小档位，越界取最近端点，不改运行值。
    #[test]
    fn nearest_step_ties_and_out_of_range() {
        let steps = [80u32, 120, 160, 200, 300];
        assert_eq!(nearest_step_index(80, &steps), 0);
        assert_eq!(nearest_step_index(120, &steps), 1);
        assert_eq!(nearest_step_index(150, &steps), 2);
        assert_eq!(nearest_step_index(140, &steps), 1);
        assert_eq!(nearest_step_index(160, &steps), 2);
        assert_eq!(nearest_step_index(600, &steps), 4);
        assert_eq!(nearest_step_index(0, &steps), 0);
        // 与真实档位常量匹配
        assert_eq!(
            nearest_step_index(150, &WATER_TARGET_STEPS_MS),
            nearest_step_index(150, &steps)
        );
    }

    /// 空槽位下重复清理托盘安全（不创建真实托盘）。
    #[test]
    fn shutdown_tray_is_idempotent_and_safe_when_empty() {
        shutdown_tray();
        shutdown_tray();
        TRAY_ICON.with(|slot| assert!(slot.borrow().is_none()));
    }
}
