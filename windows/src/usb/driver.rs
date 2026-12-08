//! libwdi 内嵌：把 WinUSB 绑到安卓设备 / AOA 配件设备，让 libusb 能打开它们。
//!
//! 结构体布局与函数签名直接照抄上游 `libwdi.h`（v1.5.1），不要凭记忆改动：
//! 错一个字段就是内存踩踏。
//!
//! DLL 以 `include_bytes!` 内嵌，运行时释放到 `%LOCALAPPDATA%\UDP2CAL\libwdi.dll`
//! 再 `LoadLibraryW`——这样发布物仍是单文件（LGPL 要求可替换，见 vendor/libwdi/README.md）。

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::path::PathBuf;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_ICONINFORMATION, MB_OK, MessageBoxW, SW_SHOWNORMAL};
use windows::core::{PCWSTR, w};

const LIBWDI_DLL: &[u8] = include_bytes!("../../../vendor/libwdi/x86_64/libwdi.dll");

// ── 上游 ABI（libwdi.h）────────────────────────────────────────────────
const WDI_WINUSB: c_int = 0;

#[repr(C)]
struct WdiDeviceInfo {
    next: *mut WdiDeviceInfo,
    vid: u16,
    pid: u16,
    is_composite: i32,
    mi: u8,
    desc: *mut c_char,
    driver: *mut c_char,
    device_id: *mut c_char,
    hardware_id: *mut c_char,
    compatible_id: *mut c_char,
    upper_filter: *mut c_char,
    driver_version: u64,
}

#[repr(C)]
struct WdiOptionsCreateList {
    list_all: i32,
    list_hubs: i32,
    trim_whitespaces: i32,
}

#[repr(C)]
struct WdiOptionsPrepareDriver {
    driver_type: c_int,
    vendor_name: *mut c_char,
    device_guid: *mut c_char,
    disable_cat: i32,
    disable_signing: i32,
    cert_subject: *mut c_char,
    use_wcid_driver: i32,
    external_inf: i32,
}

#[repr(C)]
struct WdiOptionsInstallDriver {
    hwnd: *mut c_void,
    install_filter_driver: i32,
    pending_install_timeout: u32,
}

type CreateList = unsafe extern "system" fn(*mut *mut WdiDeviceInfo, *const WdiOptionsCreateList) -> c_int;
type DestroyList = unsafe extern "system" fn(*mut WdiDeviceInfo) -> c_int;
type PrepareDriver =
    unsafe extern "system" fn(*mut WdiDeviceInfo, *const c_char, *const c_char, *const WdiOptionsPrepareDriver) -> c_int;
type InstallDriver =
    unsafe extern "system" fn(*mut WdiDeviceInfo, *const c_char, *const c_char, *const WdiOptionsInstallDriver) -> c_int;
type StrError = unsafe extern "system" fn(c_int) -> *const c_char;

/// 已加载的 libwdi。
pub struct Libwdi {
    create_list: CreateList,
    destroy_list: DestroyList,
    prepare_driver: PrepareDriver,
    install_driver: InstallDriver,
    strerror: StrError,
}

/// 一次安装动作的汇总：`seen` 用于区分"没有安卓设备"和"都已经绑好了"。
#[derive(Debug, Clone)]
pub struct InstallSummary {
    /// 枚举到的安卓/AOA 设备数（含已绑定的）
    pub seen: usize,
    /// 实际尝试安装的设备结果（已绑定的不尝试，因此不计入）
    pub outcomes: Vec<InstallOutcome>,
}

impl InstallSummary {
    /// 是否需要（且需要）安装：存在设备但都已绑定 → false
    pub fn all_bound(&self) -> bool {
        self.seen > 0 && self.outcomes.is_empty()
    }
}

/// 一个设备的只读快照（自测与日志用）。
#[derive(Debug, Clone)]
pub struct DeviceSnapshot {
    pub vid: u16,
    pub pid: u16,
    pub mi: u8,
    pub is_composite: bool,
    pub desc: String,
    pub driver: String,
    pub hardware_id: String,
}

/// 一次安装尝试的结果（给 UI/日志用，已本地化前的原始事实）。
#[derive(Debug, Clone)]
pub struct InstallOutcome {
    pub target: String,
    pub ok: bool,
    pub detail: String,
}

fn dll_path() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    base.join("UDP2CAL").join("libwdi.dll")
}

/// 把内嵌 DLL 释放到磁盘（内容不同才重写，避免每次都碰杀软）。
fn ensure_dll_extracted() -> Result<PathBuf, String> {
    let path = dll_path();
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("创建目录失败: {e}"))?;
    }
    let need_write = match std::fs::metadata(&path) {
        Ok(meta) => meta.len() != LIBWDI_DLL.len() as u64,
        Err(_) => true,
    };
    if need_write {
        std::fs::write(&path, LIBWDI_DLL).map_err(|e| format!("释放 libwdi.dll 失败: {e}"))?;
    }
    Ok(path)
}

impl Libwdi {
    pub fn load() -> Result<Self, String> {
        let path = ensure_dll_extracted()?;
        let wide: Vec<u16> = path
            .to_string_lossy()
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        // SAFETY: wide 以 0 结尾且在本作用域内存活；句柄故意不释放（进程内单例）
        let module = unsafe { LoadLibraryW(PCWSTR::from_raw(wide.as_ptr())) }
            .map_err(|e| format!("加载 libwdi.dll 失败: {e}"))?;
        unsafe fn sym<T: Copy>(module: windows::Win32::Foundation::HMODULE, name: &str) -> Result<T, String> {
            let cname = CString::new(name).unwrap();
            // SAFETY: GetProcAddress 返回的符号类型由调用方保证与 DLL 导出一致
            let addr = unsafe { GetProcAddress(module, windows::core::PCSTR::from_raw(cname.as_ptr() as *const u8)) }
                .ok_or_else(|| format!("libwdi.dll 缺少导出 {name}"))?;
            Ok(unsafe { std::mem::transmute_copy::<_, T>(&addr) })
        }
        // SAFETY: 名字与上游导出表一致；transmute 到对应 fn 指针类型
        unsafe {
            Ok(Self {
                create_list: sym(module, "wdi_create_list")?,
                destroy_list: sym(module, "wdi_destroy_list")?,
                prepare_driver: sym(module, "wdi_prepare_driver")?,
                install_driver: sym(module, "wdi_install_driver")?,
                strerror: sym(module, "wdi_strerror")?,
            })
        }
    }

    /// 只读枚举当前设备（验证 ABI 布局用；不触发任何安装动作）。
    pub fn snapshot(&self) -> Result<Vec<DeviceSnapshot>, String> {
        let mut head: *mut WdiDeviceInfo = std::ptr::null_mut();
        let opts = WdiOptionsCreateList {
            list_all: 1,
            list_hubs: 0,
            trim_whitespaces: 1,
        };
        // SAFETY: 按上游契约传入 options 指针；成功时 head 由 libwdi 分配
        let rc = unsafe { (self.create_list)(&mut head, &opts) };
        if rc < 0 {
            return Err(self.error_text(rc));
        }
        let mut rows = Vec::new();
        let mut node = head;
        while !node.is_null() {
            // SAFETY: node 来自 libwdi 链表，存活到 destroy_list
            let info = unsafe { &*node };
            rows.push(DeviceSnapshot {
                vid: info.vid,
                pid: info.pid,
                mi: info.mi,
                is_composite: info.is_composite != 0,
                desc: unsafe { cstr(info.desc) },
                driver: unsafe { cstr(info.driver) },
                hardware_id: unsafe { cstr(info.hardware_id) },
            });
            node = info.next;
        }
        // SAFETY: 链表由 libwdi 分配，必须用它的接口释放
        unsafe { (self.destroy_list)(head) };
        Ok(rows)
    }

    pub fn error_text(&self, code: c_int) -> String {
        // SAFETY: wdi_strerror 返回 DLL 内的静态 NUL 结尾字符串
        unsafe {
            let ptr = (self.strerror)(code);
            if ptr.is_null() {
                format!("错误码 {code}")
            } else {
                CStr::from_ptr(ptr).to_string_lossy().into_owned()
            }
        }
    }

    /// 对"当前接入的所有安卓/AOA 设备"安装 WinUSB。
    ///
    /// 需要管理员权限：`wdi_install_driver` 会调用内嵌 installer 弹 UAC；
    /// 非提升进程会直接返回 `WDI_ERROR_NEEDS_ADMIN(-15)`。
    pub fn install_winusb_for_android(
        &self,
        rounds: u32,
        wait_between: std::time::Duration,
    ) -> InstallSummary {
        let mut summary = InstallSummary {
            seen: 0,
            outcomes: Vec::new(),
        };
        for round in 0..rounds {
            let Some((seen, outcomes)) = self.install_once() else {
                break;
            };
            summary.seen = summary.seen.max(seen);
            let did_work = outcomes.iter().any(|o| o.ok);
            summary.outcomes.extend(outcomes);
            if !did_work {
                break;
            }
            // 配件模式设备只有在握手之后才出现，等它重枚举后再补一轮
            if round + 1 < rounds {
                std::thread::sleep(wait_between);
            }
        }
        // 最后一件事：把 18D1:2D00..2D05 的驱动包预装进驱动库，
        // 这样手机被切到配件模式时 PnP 会自动绑定，不需要"再点一次安装"
        let work_dir = std::env::temp_dir().join("UDP2CAL_libwdi");
        let _ = std::fs::create_dir_all(&work_dir);
        summary.outcomes.extend(self.prestage_aoa(&work_dir));
        summary
    }

    /// 返回 (枚举到的安卓设备数, 实际尝试安装的结果)
    /// 预装 AOA 固件 ID（`18D1:2D00..2D05`）的 WinUSB 驱动包。
    ///
    /// 这些设备**只在握手之后**才出现，而握手又需要驱动——先有鸡还是先有蛋。
    /// 更糟的是：配件模式无驱动时 ROM 几秒就把手机踢回 MTP，等它出现再装根本来不及。
    ///
    /// 解法：现在就用 libwdi 生成对应硬件 ID 的 INF/CAT，再用 pnputil 放进驱动库；
    /// 等设备真正出现时 PnP 会自动匹配，从零安装因此只需要一次 UAC。
    pub fn prestage_aoa(&self, work_dir: &std::path::Path) -> Vec<InstallOutcome> {
        let mut outcomes = Vec::new();
        let dir = work_dir.to_string_lossy().to_string();
        let Ok(dir_c) = CString::new(dir.clone()) else {
            return outcomes;
        };
        for pid in crate::usb::aoa::AOA_PIDS {
            let hwid = format!("USB\\VID_{:04X}&PID_{:04X}", crate::usb::aoa::AOA_VID, pid);
            let Ok(hwid_c) = CString::new(hwid.clone()) else {
                continue;
            };
            let desc_c = CString::new("UDP2CAL AOA accessory").unwrap();
            let inf_name = match CString::new(format!("udp2cal_aoa_{pid:04x}.inf")) {
                Ok(c) => c,
                Err(_) => continue,
            };
            let mut info = WdiDeviceInfo {
                next: std::ptr::null_mut(),
                vid: crate::usb::aoa::AOA_VID,
                pid,
                is_composite: 0,
                mi: 0,
                desc: desc_c.as_ptr() as *mut c_char,
                driver: std::ptr::null_mut(),
                device_id: hwid_c.as_ptr() as *mut c_char,
                hardware_id: hwid_c.as_ptr() as *mut c_char,
                compatible_id: std::ptr::null_mut(),
                upper_filter: std::ptr::null_mut(),
                driver_version: 0,
            };
            let prep = WdiOptionsPrepareDriver {
                driver_type: WDI_WINUSB,
                vendor_name: std::ptr::null_mut(),
                device_guid: std::ptr::null_mut(),
                disable_cat: 0,
                disable_signing: 0,
                cert_subject: std::ptr::null_mut(),
                use_wcid_driver: 0,
                external_inf: 0,
            };
            // SAFETY: 所有指针都指向本作用域内存活的 CString/结构体
            let rc = unsafe {
                (self.prepare_driver)(&mut info as *mut _, dir_c.as_ptr(), inf_name.as_ptr(), &prep)
            };
            if rc < 0 {
                outcomes.push(InstallOutcome {
                    target: hwid,
                    ok: false,
                    detail: format!("生成 INF 失败: {}", self.error_text(rc)),
                });
                continue;
            }
            let inf_path = std::path::Path::new(&dir).join(inf_name.to_string_lossy().as_ref());
            let output = std::process::Command::new("pnputil")
                .arg("/add-driver")
                .arg(&inf_path)
                .arg("/install")
                .output();
            let ok = output.as_ref().map(|o| o.status.success()).unwrap_or(false);
            let detail = match &output {
                Ok(o) => {
                    let text = String::from_utf8_lossy(&o.stdout).trim().to_string();
                    text.lines().last().unwrap_or("").to_string()
                }
                Err(e) => format!("pnputil 调用失败: {e}"),
            };
            outcomes.push(InstallOutcome {
                target: hwid,
                ok,
                detail: if ok { format!("已预装（{detail}）") } else { detail },
            });
        }
        outcomes
    }

    fn install_once(&self) -> Option<(usize, Vec<InstallOutcome>)> {
        let mut head: *mut WdiDeviceInfo = std::ptr::null_mut();
        let opts = WdiOptionsCreateList {
            list_all: 1,
            list_hubs: 0,
            trim_whitespaces: 1,
        };
        // SAFETY: 按上游契约传入 options 指针；成功时 head 由 libwdi 分配，末尾用 destroy_list 释放
        let rc = unsafe { (self.create_list)(&mut head, &opts) };
        if rc < 0 {
            eprintln!("[USB/Driver] wdi_create_list 失败: {}", self.error_text(rc));
            return None;
        }

        let work_dir = std::env::temp_dir().join("UDP2CAL_libwdi");
        let _ = std::fs::create_dir_all(&work_dir);
        let inf_name = CString::new("udp2cal_winusb.inf").unwrap();
        let mut outcomes = Vec::new();
        let mut seen = 0usize;

        let mut node = head;
        while !node.is_null() {
            // SAFETY: node 来自 libwdi 的链表，存活到 destroy_list
            let info = unsafe { &*node };
            let next = info.next;
            if crate::usb::aoa::is_android_vid(info.vid) {
                seen += 1;
                let driver = unsafe { cstr(info.driver) };
                let hwid = unsafe { cstr(info.hardware_id) };
                // 已经绑过 libusb 系驱动就别重复装（重复装会反复弹 UAC）
                let already = {
                    let d = driver.to_ascii_lowercase();
                    d.contains("winusb") || d.contains("libusb")
                };
                if !already {
                    outcomes.push(self.install_one(info, &work_dir, &inf_name));
                }
                let _ = hwid;
            }
            node = next;
        }
        // SAFETY: 链表由 libwdi 分配，必须用它的接口释放
        unsafe { (self.destroy_list)(head) };
        Some((seen, outcomes))
    }

    fn install_one(&self, info: &WdiDeviceInfo, work_dir: &std::path::Path, inf_name: &CStr) -> InstallOutcome {
        let target = format!(
            "{:04x}:{:04x}{} ({})",
            info.vid,
            info.pid,
            if info.mi != 0 || info.is_composite != 0 {
                format!(" MI_{:02}", info.mi)
            } else {
                String::new()
            },
            unsafe { cstr(info.desc) }
        );
        let dir = work_dir.to_string_lossy().to_string();
        let dir_c = match CString::new(dir) {
            Ok(c) => c,
            Err(e) => {
                return InstallOutcome {
                    target,
                    ok: false,
                    detail: format!("路径非法: {e}"),
                };
            }
        };
        let prep = WdiOptionsPrepareDriver {
            driver_type: WDI_WINUSB,
            vendor_name: std::ptr::null_mut(),
            device_guid: std::ptr::null_mut(),
            disable_cat: 0,
            disable_signing: 0,
            cert_subject: std::ptr::null_mut(),
            use_wcid_driver: 0,
            external_inf: 0,
        };
        // SAFETY: 指针均指向本作用域内有效的 CString/结构体
        let rc = unsafe { (self.prepare_driver)(info as *const _ as *mut _, dir_c.as_ptr(), inf_name.as_ptr(), &prep) };
        if rc < 0 {
            return InstallOutcome {
                target,
                ok: false,
                detail: format!("生成 INF 失败: {}", self.error_text(rc)),
            };
        }
        let inst = WdiOptionsInstallDriver {
            hwnd: std::ptr::null_mut(),
            install_filter_driver: 0,
            pending_install_timeout: 60_000,
        };
        // SAFETY: 同上
        let rc = unsafe { (self.install_driver)(info as *const _ as *mut _, dir_c.as_ptr(), inf_name.as_ptr(), &inst) };
        InstallOutcome {
            target,
            ok: rc >= 0,
            detail: if rc >= 0 {
                "WinUSB 已绑定".to_string()
            } else {
                self.error_text(rc)
            },
        }
    }
}

unsafe fn cstr(ptr: *const c_char) -> String {
    if ptr.is_null() {
        return String::new();
    }
    // SAFETY: libwdi 返回的字符串为 NUL 结尾且在本进程内有效
    unsafe { CStr::from_ptr(ptr).to_string_lossy().into_owned() }
}

/// 当前进程是否已提升（管理员）。
pub fn is_elevated() -> bool {
    // SAFETY: 句柄由系统写入，失败时返回 Err，不产生悬垂引用
    unsafe {
        let mut token = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
            return false;
        }
        let mut elevation = TOKEN_ELEVATION::default();
        let mut size = 0u32;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            Some(&mut elevation as *mut _ as *mut c_void),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut size,
        )
        .is_ok();
        let _ = CloseHandle(token);
        ok && elevation.TokenIsElevated != 0
    }
}

/// 以管理员身份重启自身执行驱动安装（结果由子进程弹框告知）。
pub fn relaunch_elevated() -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| format!("获取自身路径失败: {e}"))?;
    let exe_w: Vec<u16> = exe.to_string_lossy().encode_utf16().chain(std::iter::once(0)).collect();
    let params_w: Vec<u16> = "--usb-install-driver".encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: 两个字符串都以 0 结尾且在本作用域内存活
    let h = unsafe {
        ShellExecuteW(
            None,
            w!("runas"),
            PCWSTR::from_raw(exe_w.as_ptr()),
            PCWSTR::from_raw(params_w.as_ptr()),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    // ShellExecuteW 返回值 <= 32 表示失败（32 = SE_ERR_* 起）
    if h.0 as isize <= 32 {
        return Err("请求管理员权限失败（UAC 被拒绝？）".into());
    }
    Ok(())
}

/// 提升后的子进程入口：装驱动 → 弹框告知结果 → 退出。
pub fn run_elevated_install_cli() {
    // 该入口由提权子进程执行：不初始化 logger（避免与主进程争用日志文件）
    let summary = match Libwdi::load() {
        Ok(lib) => {
            let summary = lib.install_winusb_for_android(3, std::time::Duration::from_secs(4));
            if summary.outcomes.is_empty() {
                if summary.all_bound() {
                    format!(
                        "已枚举到 {} 个安卓接口，全部已绑定 WinUSB，无需安装。\n\n如果 USB 链路仍提示缺少驱动，请重新插拔手机后再试。",
                        summary.seen
                    )
                } else {
                    "未发现安卓设备。\n\n请先插好手机（并关闭 USB 调试），再重新点「安装 USB 驱动」。".to_string()
                }
            } else {
                let outcomes = &summary.outcomes;
                let mut text = String::new();
                let mut ok = 0;
                for o in outcomes {
                    text.push_str(&format!("{} — {}: {}\n", o.target, if o.ok { "成功" } else { "失败" }, o.detail));
                    if o.ok {
                        ok += 1;
                    }
                }
                format!("{ok}/{} 个接口已绑定 WinUSB\n\n{text}", outcomes.len())
            }
        }
        Err(e) => format!("libwdi 不可用：{e}"),
    };
    eprintln!("[USB/Driver] {summary}");
    // GUI 子系统进程没有控制台，结果必须落盘才可观测（也便于事后排查）
    let log_path = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("UDP2CAL")
        .join("usb_driver.log");
    if let Some(dir) = log_path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
    {
        use std::io::Write;
        let _ = writeln!(file, "--- {} ---\n{summary}", "install run");
    }
    // --quiet：脚本化/自动化测试时不要弹框（结果已经落盘 + 进日志）
    if !std::env::args().any(|a| a == "--quiet") {
        show_message(
            "UDP2CAL — USB 驱动安装",
            &summary,
            summary.starts_with("0/") || summary.contains("失败"),
        );
    }
}

fn show_message(title: &str, text: &str, error: bool) {
    let title_w: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
    let text_w: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let icon = if error { MB_ICONERROR } else { MB_ICONINFORMATION };
    // SAFETY: 两个宽字符串都以 0 结尾且在本作用域内存活
    unsafe {
        MessageBoxW(
            None,
            PCWSTR::from_raw(text_w.as_ptr()),
            PCWSTR::from_raw(title_w.as_ptr()),
            MB_OK | icon,
        );
    }
}
