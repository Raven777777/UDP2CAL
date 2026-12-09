//! libwdi 内嵌：把 WinUSB 绑到安卓设备 / AOA 配件设备，让 libusb 能打开它们。
//!
//! 结构体布局与函数签名直接照抄上游 `libwdi.h`（v1.5.1），不要凭记忆改动：
//! 错一个字段就是内存踩踏。
//!
//! DLL 以 `include_bytes!` 内嵌，运行时释放到 `%LOCALAPPDATA%\UDP2CAL\libwdi.dll`
//! 再 `LoadLibraryW`——这样发布物仍是单文件（LGPL 要求可替换，见 vendor/libwdi/README.md）。

use std::ffi::{CStr, CString, OsStr, c_char, c_int, c_void};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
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
///
/// ⚠ 逐设备绑定与 AOA 预装必须分开记：预装只是往驱动库里放包，
/// 它**不能让手机接口可用**。历史实现把两者混在 `outcomes` 里，
/// 于是"手机没插"的安装也会报成"N/N 个接口已绑定 WinUSB"，
/// 用户按提示插上手机启用链路却只看到「USB 缺驱动」。
#[derive(Debug, Clone)]
pub struct InstallSummary {
    /// 枚举到的安卓/AOA 设备数（含已绑定的）
    pub seen: usize,
    /// 逐设备绑定结果（已绑定的不尝试，因此不计入）
    pub outcomes: Vec<InstallOutcome>,
    /// AOA 固件 ID 的预装结果（包进了驱动库，与"设备已绑定"无关）
    pub prestaged: Vec<InstallOutcome>,
}

impl InstallSummary {
    /// 是否存在设备且都已绑定（因此这次没做任何绑定动作）
    pub fn all_bound(&self) -> bool {
        self.seen > 0 && self.outcomes.is_empty()
    }

    pub fn bound_ok(&self) -> usize {
        self.outcomes.iter().filter(|o| o.ok).count()
    }

    pub fn prestaged_ok(&self) -> usize {
        self.prestaged.iter().filter(|o| o.ok).count()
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

/// 本程序生成的 INF 文件名前缀——驱动库条目的识别指纹。
///
/// 卸载靠它和 `pnputil /enum-drivers` 的 `Original Name` 精确匹配，
/// 不需要维护"装过什么"的清单，因此对手动 pnputil、旧版本、别的工具都成立。
pub const INF_PREFIX: &str = "udp2cal_";

/// 逐设备绑定用的固定 INF 名（安装与预装共用这套命名）。
const WUSB_INF: &str = "udp2cal_winusb.inf";

fn local_app_dir() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("UDP2CAL")
}

fn dll_path() -> PathBuf {
    local_app_dir().join("libwdi.dll")
}

/// 生成 INF/CAT 的工作目录（本程序独占，卸载时整体删除）。
fn work_dir() -> PathBuf {
    std::env::temp_dir().join("UDP2CAL_libwdi")
}

fn system_root() -> PathBuf {
    std::env::var_os("SystemRoot")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"))
}

/// `pnputil` 绝对路径。
///
/// ⚠ 必须绝对路径：本程序会把自己以管理员身份重启去调它，按名调用会让
/// PATH/CWD 劫持变成"以管理员权限执行任意程序"。
fn pnputil_path() -> PathBuf {
    system_root().join("System32").join("pnputil.exe")
}

/// 驱动库文件仓目录：`udp2cal_*` 子目录存在 == 我们的包还在。
fn driver_store_repository() -> PathBuf {
    system_root()
        .join("System32")
        .join("DriverStore")
        .join("FileRepository")
}

/// GUI 子系统进程默认会给子控制台程序开一个窗口，
/// 每次探测都闪一下黑框是不可接受的。
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// 安装时等手机出现的上限。用户常在插好手机前就点了安装。
const DEVICE_WAIT: Duration = Duration::from_secs(8);

fn run_pnputil(args: &[&OsStr]) -> std::io::Result<Output> {
    Command::new(pnputil_path())
        .args(args)
        .creation_flags(CREATE_NO_WINDOW)
        .output()
}

/// 驱动库里的一条发布包记录。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageEntry {
    /// 发布名（`oemNN.inf`），删除时用它
    pub published: String,
    /// 原始 INF 名（`udp2cal_*.inf`），识别指纹
    pub original: String,
}

/// 本程序在驱动库里的痕迹。`error` 有值时 `packages` 不可信（按"未安装"处理）。
#[derive(Debug, Clone, Default)]
pub struct Footprint {
    pub packages: Vec<PackageEntry>,
    pub error: Option<String>,
}

impl Footprint {
    pub fn installed(&self) -> bool {
        !self.packages.is_empty()
    }

    pub fn count(&self) -> usize {
        self.packages.len()
    }

    /// 某个原始 INF 是否已经在驱动库里（安装侧据此跳过重复预装）
    pub fn has_original(&self, inf: &str) -> bool {
        self.packages
            .iter()
            .any(|p| p.original.eq_ignore_ascii_case(inf))
    }

    /// 是否**绑定过设备**：逐设备绑定用的固定 INF 名在库里。
    ///
    /// 与 `installed()` 的区别：只预装过 AOA 包（装的时候没插手机）也算
    /// "库里有包"，但手机接口一个都没绑过——此时不能给用户「USB 链路」入口，
    /// 点了必然缺驱动。
    pub fn has_device_binding(&self) -> bool {
        self.has_original(WUSB_INF)
    }
}

/// 托盘需要的最小状态：库里有没有包、有没有真正绑定过设备。
///
/// 两者分开是因为它们回答不同的问题：
/// - `installed`：有没有东西可卸载
/// - `bound`：能不能用 USB 链路（只预装过 AOA 包不算）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DriverUi {
    pub installed: bool,
    pub bound: bool,
}

pub fn ui_state() -> DriverUi {
    let footprint = probe();
    DriverUi {
        installed: footprint.installed(),
        bound: footprint.has_device_binding(),
    }
}

/// 完整探测（`pnputil /enum-drivers`）：拿到发布名，可直接用于卸载。
///
/// 非提升权限即可运行（实测），因此"菜单文案"和"卸载动作"可以分开：
/// 只有真正删除才需要 UAC。
pub fn probe() -> Footprint {
    match enumerate() {
        Ok(packages) => Footprint {
            packages,
            error: None,
        },
        Err(e) => Footprint {
            packages: Vec::new(),
            error: Some(e),
        },
    }
}

/// 快速探测：只读文件仓目录，几毫秒。给周期轮询用（探测结果只需 bool）。
/// `None` = 目录不可读，调用方应保留上一次的状态。
pub fn quick_installed() -> Option<bool> {
    let dir = std::fs::read_dir(driver_store_repository()).ok()?;
    Some(dir.flatten().any(|entry| {
        entry
            .file_name()
            .to_string_lossy()
            .to_ascii_lowercase()
            .starts_with(INF_PREFIX)
    }))
}

// ── 卸载：只删本程序装的东西 ────────────────────────────────────────────
//
// 四类残留，只有前两类归我们（实测确认）：
//   A 本程序释放物   %TEMP%\UDP2CAL_libwdi\*、%LOCALAPPDATA%\UDP2CAL\libwdi.dll
//   B 驱动库包       oemNN.inf + DriverStore\FileRepository\udp2cal_*
//   C 签名证书       CN=... (libwdi autogenerated) —— 与 Zadig 同款，默认不动
//   D 系统           inbox winusb.inf / setupapi.dev.log / 设备节点 —— 不碰

/// 一次驱动操作的类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Op {
    Install,
    Uninstall,
}

impl Op {
    /// 写进结果文件的标识（跨版本稳定，不要改）
    pub fn name(self) -> &'static str {
        match self {
            Self::Install => "install",
            Self::Uninstall => "uninstall",
        }
    }

    /// 提权重启自身时传的参数
    pub fn cli_arg(self) -> &'static str {
        match self {
            Self::Install => "--usb-install-driver",
            Self::Uninstall => "--usb-uninstall-driver",
        }
    }

    fn from_name(name: &str) -> Option<Self> {
        match name {
            "install" => Some(Self::Install),
            "uninstall" => Some(Self::Uninstall),
            _ => None,
        }
    }
}

/// 一次操作的结论（UI 文案与日志共用）。`seen` 只对安装有意义：
/// 用来区分"没插手机"和"设备都在、只是已经绑好了"。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriverReport {
    pub op: Op,
    pub seen: usize,
    /// 逐设备绑定：成功 / 失败
    pub ok: usize,
    pub failed: usize,
    /// AOA 预装包：成功 / 失败（与设备绑定无关，别混算）
    pub prestaged: usize,
    pub prestage_failed: usize,
    pub details: Vec<String>,
}

impl DriverReport {
    fn failed(op: Op, error: &str) -> Self {
        Self {
            op,
            seen: 0,
            ok: 0,
            failed: 1,
            prestaged: 0,
            prestage_failed: 0,
            details: vec![error.to_string()],
        }
    }
}

impl InstallSummary {
    pub fn report(&self) -> DriverReport {
        let ok = self.bound_ok();
        let prestaged = self.prestaged_ok();
        let mut details: Vec<String> = self
            .outcomes
            .iter()
            .map(|o| {
                format!(
                    "绑定 {} -> {} ({})",
                    o.target,
                    if o.ok { "成功" } else { "失败" },
                    o.detail
                )
            })
            .collect();
        details.extend(self.prestaged.iter().map(|o| {
            format!(
                "预装 {} -> {} ({})",
                o.target,
                if o.ok { "成功" } else { "失败" },
                o.detail
            )
        }));
        DriverReport {
            op: Op::Install,
            seen: self.seen,
            ok,
            failed: self.outcomes.len() - ok,
            prestaged,
            prestage_failed: self.prestaged.len() - prestaged,
            details,
        }
    }
}

/// 卸载结果：删掉了哪些发布名、哪些失败、清掉了多少个本程序文件。
#[derive(Debug, Clone, Default)]
pub struct UninstallSummary {
    pub removed: Vec<String>,
    pub failures: Vec<(String, String)>,
    pub cleaned_files: usize,
}

impl UninstallSummary {
    pub fn report(&self) -> DriverReport {
        let mut details: Vec<String> = self
            .removed
            .iter()
            .map(|name| format!("{name} -> 已删除"))
            .collect();
        details.extend(
            self.failures
                .iter()
                .map(|(name, err)| format!("{name} -> 失败 ({err})")),
        );
        DriverReport {
            op: Op::Uninstall,
            seen: self.removed.len() + self.failures.len(),
            ok: self.removed.len(),
            failed: self.failures.len(),
            prestaged: 0,
            prestage_failed: 0,
            details,
        }
    }
}

/// 删除驱动库里所有 `udp2cal_*` 包，再清掉本程序自己释放的文件。
///
/// 需要管理员权限（`pnputil /delete-driver` 会拒绝非提升进程）。
pub fn uninstall() -> Result<UninstallSummary, String> {
    report(1, 3, &crate::i18n::t("drv.step_scan_store"));
    let started = Instant::now();
    let footprint = probe();
    record_timing("探测驱动库（pnputil /enum-drivers）", started);
    if let Some(e) = footprint.error {
        return Err(e);
    }
    let mut summary = UninstallSummary::default();
    for package in &footprint.packages {
        report(
            2,
            3,
            &crate::i18n::tf("drv.step_delete", &[("name", &package.published)]),
        );
        let started = Instant::now();
        let outcome = delete_package(&package.published);
        record_timing(format!("删除 {}", package.published), started);
        match outcome {
            Ok(()) => summary.removed.push(package.published.clone()),
            Err(e) => summary.failures.push((package.published.clone(), e)),
        }
    }
    // 只有全部删除成功才清本程序的临时文件：失败时留着 INF/DLL 便于重试
    report(3, 3, &crate::i18n::t("drv.step_cleanup"));
    let started = Instant::now();
    summary.cleaned_files = if summary.failures.is_empty() {
        cleanup_local_files()
    } else {
        0
    };
    record_timing("清理本程序文件", started);
    Ok(summary)
}

/// 删除单个发布包。
///
/// 先不做 `/force`：包正被设备占用时正常删除会失败并给出原因，只有失败
/// 才强制——一上来就硬删会留下"包没了但设备还挂着 WinUSB"的半删状态。
fn delete_package(published: &str) -> Result<(), String> {
    let attempt = |force: bool| -> Result<(), String> {
        let mut args = vec![
            OsStr::new("/delete-driver"),
            OsStr::new(published),
            OsStr::new("/uninstall"),
        ];
        if force {
            args.push(OsStr::new("/force"));
        }
        let out = run_pnputil(&args).map_err(|e| format!("调用 pnputil 失败: {e}"))?;
        if out.status.success() {
            return Ok(());
        }
        Err(output_tail(&out))
    };
    match attempt(false) {
        Ok(()) => Ok(()),
        // 权限不足时 /force 也无济于事，重复的报错只会让日志更难读
        Err(first) => attempt(true).map_err(|forced| {
            if forced == first {
                first
            } else {
                format!("{first}；强制删除也失败: {forced}")
            }
        }),
    }
}

/// 清掉本程序自己释放到磁盘的文件（A 类），返回删除的条目数。
pub fn cleanup_local_files() -> usize {
    let mut removed = 0usize;
    let dir = work_dir();
    if std::fs::remove_dir_all(&dir).is_ok() {
        removed += 1;
    }
    let dll = dll_path();
    if std::fs::remove_file(&dll).is_ok() {
        removed += 1;
    }
    // 空目录连同 libwdi.dll 一起删掉了才算真干净；日志文件保留（排查要用）
    if let Some(parent) = dll.parent() {
        let _ = std::fs::remove_dir(parent);
    }
    removed
}

fn output_tail(out: &Output) -> String {
    let text = String::from_utf8_lossy(&out.stdout);
    let line = text
        .lines()
        .map(str::trim)
        .rfind(|l| !l.is_empty())
        .unwrap_or("")
        .to_string();
    if line.is_empty() {
        format!("pnputil 退出码 {:?}", out.status.code())
    } else {
        line
    }
}

// ── 提权子进程 → 主进程的结果回传 ──────────────────────────────────────
//
// 非提升进程走 `runas` 重启自身，ShellExecuteW 不返回子进程的输出，
// 只能靠落盘文件回传：主进程在重启前清空文件，之后轮询"ts 不早于本次请求"
// 的新结果。这也是"点完菜单文案会变"的前提。

fn result_path() -> PathBuf {
    local_app_dir().join("driver_result.txt")
}

fn progress_path() -> PathBuf {
    local_app_dir().join("driver_progress.txt")
}

/// 当前进度（子进程写文件；弹窗与托盘文案共用同一句）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Progress {
    pub done: usize,
    pub total: usize,
    pub text: String,
}

fn write_progress(done: usize, total: usize, text: &str) {
    let path = progress_path();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let body = format!(
        "ts={}\ndone={done}\ntotal={total}\ntext={}\n",
        now_secs(),
        text.replace(['\r', '\n'], " ")
    );
    let _ = std::fs::write(&path, body);
}

/// 主进程读进度（500 ms 轮询一次，用于托盘状态行）。
pub fn read_progress() -> Option<Progress> {
    let text = std::fs::read_to_string(progress_path()).ok()?;
    let mut done = 0usize;
    let mut total = 0usize;
    let mut label = String::new();
    for line in text.lines() {
        match line.split_once('=') {
            Some(("done", value)) => done = value.parse().unwrap_or(0),
            Some(("total", value)) => total = value.parse().unwrap_or(0),
            Some(("text", value)) => label = value.to_string(),
            _ => {}
        }
    }
    if label.is_empty() {
        return None;
    }
    Some(Progress {
        done,
        total,
        text: label,
    })
}

pub fn clear_progress() {
    let _ = std::fs::remove_file(progress_path());
}

/// 进度窗回调（子进程里唯一的使用者）。
type Sink = Box<dyn Fn(&Progress)>;

thread_local! {
    /// 子进程里的进度窗：report() 同时更新它和进度文件。
    static PROGRESS_SINK: std::cell::RefCell<Option<Sink>> = const { std::cell::RefCell::new(None) };
}

/// 各步骤耗时（ms）。工作线程写、主线程收尾时读，所以不能放 thread_local。
static TIMINGS: std::sync::Mutex<Vec<(String, u128)>> = std::sync::Mutex::new(Vec::new());

fn record_timing(label: impl Into<String>, started: std::time::Instant) {
    let ms = started.elapsed().as_millis();
    if let Ok(mut timings) = TIMINGS.lock() {
        timings.push((label.into(), ms));
    }
}

/// 取走本进程记录的耗时明细（收尾时落盘）。
fn take_timings() -> Vec<String> {
    TIMINGS
        .lock()
        .map(|mut timings| {
            timings
                .drain(..)
                .map(|(label, ms)| format!("{label}: {ms} ms"))
                .collect()
        })
        .unwrap_or_default()
}

pub fn set_progress_sink(sink: Option<Sink>) {
    PROGRESS_SINK.with(|slot| *slot.borrow_mut() = sink);
}

/// 上报一步进度：写文件（给主进程）+ 通知弹窗（若在提权子进程里）。
fn report(done: usize, total: usize, text: &str) {
    let progress = Progress {
        done,
        total,
        text: text.to_string(),
    };
    write_progress(done, total, text);
    PROGRESS_SINK.with(|slot| {
        if let Some(sink) = slot.borrow().as_ref() {
            sink(&progress);
        }
    });
}

pub fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// 丢弃上一次的结果（重启子进程前调用，避免读到陈旧的"成功"）。
pub fn clear_result() {
    let _ = std::fs::remove_file(result_path());
}

fn write_result(report: &DriverReport) {
    let text = format_result(now_secs(), report);
    let path = result_path();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(&path, text);
}

fn format_result(ts: u64, report: &DriverReport) -> String {
    let mut text = format!(
        "op={}\nts={ts}\nseen={}\nok={}\nfailed={}\nprestaged={}\nprestage_failed={}\n",
        report.op.name(),
        report.seen,
        report.ok,
        report.failed,
        report.prestaged,
        report.prestage_failed
    );
    for detail in &report.details {
        // 明细是单行日志；换行会破坏 key=value 解析
        text.push_str(&format!("detail={}\n", detail.replace(['\r', '\n'], " ")));
    }
    text
}

/// 读取子进程写下的结果；文件不存在或格式不认识时返回 None。
pub fn read_result() -> Option<(u64, DriverReport)> {
    parse_result(&std::fs::read_to_string(result_path()).ok()?)
}

fn parse_result(text: &str) -> Option<(u64, DriverReport)> {
    let mut op = None;
    let mut ts = 0u64;
    let mut seen = 0usize;
    let mut ok = 0usize;
    let mut failed = 0usize;
    let mut prestaged = 0usize;
    let mut prestage_failed = 0usize;
    let mut details = Vec::new();
    for line in text.lines() {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        match key {
            "op" => op = Op::from_name(value),
            "ts" => ts = value.parse().unwrap_or(0),
            "seen" => seen = value.parse().unwrap_or(0),
            "ok" => ok = value.parse().unwrap_or(0),
            "failed" => failed = value.parse().unwrap_or(0),
            "prestaged" => prestaged = value.parse().unwrap_or(0),
            "prestage_failed" => prestage_failed = value.parse().unwrap_or(0),
            "detail" => details.push(value.to_string()),
            _ => {}
        }
    }
    Some((
        ts,
        DriverReport {
            op: op?,
            seen,
            ok,
            failed,
            prestaged,
            prestage_failed,
            details,
        },
    ))
}

fn enumerate() -> Result<Vec<PackageEntry>, String> {
    let out =
        run_pnputil(&[OsStr::new("/enum-drivers")]).map_err(|e| format!("调用 pnputil 失败: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "pnputil /enum-drivers 退出码 {:?}",
            out.status.code()
        ));
    }
    // pnputil 的标签随系统语言变化，值始终是 ASCII 的 `*.inf`；
    // 非 UTF-8 字节（中文标签）会被替换掉，不影响我们关心的字段。
    let text = String::from_utf8_lossy(&out.stdout);
    Ok(parse_enum(&text)
        .into_iter()
        .filter(|p| p.original.to_ascii_lowercase().starts_with(INF_PREFIX))
        .collect())
}

/// 解析 `/enum-drivers` 的文本输出。
///
/// 不认标签（`Published Name:` / `发布名称:` 都可能），只认每个块里的
/// `*.inf` 令牌：块内第一个是发布名，第二个是原始名。空行分块，块内顺序固定。
fn parse_enum(text: &str) -> Vec<PackageEntry> {
    fn flush(
        published: &mut Option<String>,
        original: &mut Option<String>,
        out: &mut Vec<PackageEntry>,
    ) {
        if let Some(published) = published.take() {
            out.push(PackageEntry {
                published,
                original: original.take().unwrap_or_default(),
            });
        } else {
            // 没有发布名的块不是驱动包记录，丢弃
            let _ = original.take();
        }
    }

    let mut out = Vec::new();
    let mut published = None;
    let mut original = None;
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() {
            flush(&mut published, &mut original, &mut out);
            continue;
        }
        let Some(token) = line.split_whitespace().last() else {
            continue;
        };
        if !is_inf_token(token) {
            continue;
        }
        if published.is_none() {
            published = Some(token.to_string());
        } else if original.is_none() {
            original = Some(token.to_string());
        }
    }
    flush(&mut published, &mut original, &mut out);
    out
}

fn is_inf_token(token: &str) -> bool {
    let lower = token.trim().to_ascii_lowercase();
    let Some(stem) = lower.strip_suffix(".inf") else {
        return false;
    };
    !stem.is_empty()
        && stem
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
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
        wait_between: Duration,
    ) -> InstallSummary {
        let mut summary = InstallSummary {
            seen: 0,
            outcomes: Vec::new(),
            prestaged: Vec::new(),
        };
        report(1, 4, &crate::i18n::t("drv.step_scan_phone"));
        // 先给设备一点时间出现：常见顺序是"点安装 → 才把手机插上"，
        // 而真正需要绑定的正是刚插上来的这台。等不到也照常往下走。
        if !self.wait_for_device(DEVICE_WAIT) {
            eprintln!(
                "[USB/Driver] {}s 内没有枚举到安卓设备，本次只能预装 AOA 驱动包",
                DEVICE_WAIT.as_secs()
            );
        }
        report(2, 4, &crate::i18n::t("drv.step_bind"));
        // 已经绑定过的手机（vid, pid）：一台手机只要有一个接口绑上 WinUSB，
        // libusb 就能打开它（open_normal_mode 只取第一个能开的设备），
        // 再绑第二个接口纯属白等——实测每绑一个接口 39 s，全花在 Windows 的
        // PnP 驱动替换上（签名只有 350 ms）。
        let mut bound_phones: Vec<(u16, u16)> = Vec::new();
        // 先按"这台手机已经有接口绑上 WinUSB"判一遍：否则下次运行会把同一台
        // 手机的第二个接口再绑一次（又是 39 s），而 libusb 根本用不到它。
        if let Ok(rows) = self.snapshot() {
            for row in rows {
                if crate::usb::aoa::is_android_vid(row.vid)
                    && !crate::usb::aoa::AOA_PIDS.contains(&row.pid)
                    && is_winusb_driver(&row.driver)
                {
                    let phone = (row.vid, row.pid);
                    if !bound_phones.contains(&phone) {
                        bound_phones.push(phone);
                    }
                }
            }
        }
        for round in 0..rounds {
            let Some((seen, outcomes)) = self.install_once(&mut bound_phones) else {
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
        report(3, 4, &crate::i18n::t("drv.step_stage"));
        let work_dir = work_dir();
        let _ = std::fs::create_dir_all(&work_dir);
        summary.prestaged = self.prestage_aoa(&work_dir);
        report(4, 4, &crate::i18n::t("drv.step_done"));
        summary
    }

    /// 等一台安卓设备出现（最多 `timeout`）。仅用于"点得太早"的场景，
    /// 等不到不算错误：预装包照样有价值，文案会明确告诉用户去插手机。
    fn wait_for_device(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        loop {
            // snapshot 只读枚举（不安装），几毫秒
            if let Ok(rows) = self.snapshot()
                && rows
                    .iter()
                    .any(|row| crate::usb::aoa::is_android_vid(row.vid))
            {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(500));
        }
    }

    /// 返回 (枚举到的安卓设备数, 实际尝试安装的结果)
    /// 预装 AOA 固件 ID（`18D1:2D00..2D05`）的 WinUSB 驱动包。
    ///
    /// 这些设备**只在握手之后**才出现，而握手又需要驱动——先有鸡还是先有蛋。
    /// 更糟的是：配件模式无驱动时 ROM 几秒就把手机踢回 MTP，等它出现再装根本来不及。
    ///
    /// 解法：现在就用 libwdi 生成对应硬件 ID 的 INF/CAT，再用 pnputil 放进驱动库；
    /// 等设备真正出现时 PnP 会自动匹配，从零安装因此只需要一次 UAC。
    pub fn prestage_aoa(&self, work_dir: &Path) -> Vec<InstallOutcome> {
        let mut outcomes = Vec::new();
        let dir = work_dir.to_string_lossy().to_string();
        let Ok(dir_c) = CString::new(dir.clone()) else {
            return outcomes;
        };
        // 幂等：同名包已在驱动库里就跳过。
        //
        // libwdi 生成的 INF 把 `DriverVer` 打成当天日期，`pnputil /add-driver`
        // 因此每次都当新包收下——实测同一 PID 堆了 3 份（本机 20 个包）。
        // 预装是"驱动库里有没有覆盖这些硬件 ID 的包"，已经覆盖就没必要再加。
        let started = Instant::now();
        let footprint = probe();
        record_timing("探测驱动库（pnputil /enum-drivers）", started);
        let mut skipped = 0usize;
        for pid in crate::usb::aoa::AOA_PRESTAGE_PIDS {
            let inf_file = format!("udp2cal_aoa_{pid:04x}.inf");
            if footprint.has_original(&inf_file) {
                skipped += 1;
                continue;
            }
            let hwid = format!("USB\\VID_{:04X}&PID_{:04X}", crate::usb::aoa::AOA_VID, pid);
            let Ok(hwid_c) = CString::new(hwid.clone()) else {
                continue;
            };
            let desc_c = CString::new("UDP2CAL AOA accessory").unwrap();
            let inf_name = match CString::new(inf_file.clone()) {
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
            let started = Instant::now();
            let rc = unsafe {
                (self.prepare_driver)(&mut info as *mut _, dir_c.as_ptr(), inf_name.as_ptr(), &prep)
            };
            record_timing(format!("生成并签名 INF（预装 {pid:04x}）"), started);
            if rc < 0 {
                outcomes.push(InstallOutcome {
                    target: hwid,
                    ok: false,
                    detail: format!("生成 INF 失败: {}", self.error_text(rc)),
                });
                continue;
            }
            let inf_path = std::path::Path::new(&dir).join(inf_name.to_string_lossy().as_ref());
            let started = Instant::now();
            let output = run_pnputil(&[
                OsStr::new("/add-driver"),
                inf_path.as_os_str(),
                OsStr::new("/install"),
            ]);
            record_timing(format!("pnputil /add-driver（预装 {pid:04x}）"), started);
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
        if skipped > 0 {
            eprintln!("[USB/Driver] 已有同名驱动包，跳过预装: {skipped} 个");
        }
        outcomes
    }

    fn install_once(
        &self,
        bound_phones: &mut Vec<(u16, u16)>,
    ) -> Option<(usize, Vec<InstallOutcome>)> {
        let mut head: *mut WdiDeviceInfo = std::ptr::null_mut();
        let opts = WdiOptionsCreateList {
            list_all: 1,
            list_hubs: 0,
            trim_whitespaces: 1,
        };
        // SAFETY: 按上游契约传入 options 指针；成功时 head 由 libwdi 分配，末尾用 destroy_list 释放
        let started = Instant::now();
        let rc = unsafe { (self.create_list)(&mut head, &opts) };
        record_timing("枚举设备（wdi_create_list）", started);
        if rc < 0 {
            eprintln!("[USB/Driver] wdi_create_list 失败: {}", self.error_text(rc));
            return None;
        }

        let work_dir = work_dir();
        let _ = std::fs::create_dir_all(&work_dir);
        let inf_name = CString::new(WUSB_INF).unwrap();
        let mut outcomes = Vec::new();
        let mut seen = 0usize;

        let mut node = head;
        while !node.is_null() {
            // SAFETY: node 来自 libwdi 的链表，存活到 destroy_list
            let info = unsafe { &*node };
            let next = info.next;
            if crate::usb::aoa::is_android_vid(info.vid) {
                seen += 1;
                // AOA 配件设备（18D1:2D0x）由预装包负责：预装包里已经有它的
                // 硬件 ID，PnP 会自动匹配。旧实现在这里又逐设备装了一遍，
                // 一次就是 39 s（日志里见过绑 18d1:2d00 的那一行）。
                if crate::usb::aoa::AOA_PIDS.contains(&info.pid) {
                    node = next;
                    continue;
                }
                let driver = unsafe { cstr(info.driver) };
                let phone = (info.vid, info.pid);
                // 已经绑过 WinUSB 的设备不重复装；一台手机只要有一个接口绑上，
                // 就不再绑它的其余接口（libusb 只需要一个能打开的句柄）。
                if !is_winusb_driver(&driver) && !bound_phones.contains(&phone) {
                    let outcome = self.install_one(info, &work_dir, &inf_name);
                    if outcome.ok {
                        bound_phones.push(phone);
                    }
                    outcomes.push(outcome);
                }
            }
            node = next;
        }
        // SAFETY: 链表由 libwdi 分配，必须用它的接口释放
        unsafe { (self.destroy_list)(head) };
        Some((seen, outcomes))
    }

    fn install_one(&self, info: &WdiDeviceInfo, work_dir: &Path, inf_name: &CStr) -> InstallOutcome {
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
        let started = Instant::now();
        let rc = unsafe { (self.prepare_driver)(info as *const _ as *mut _, dir_c.as_ptr(), inf_name.as_ptr(), &prep) };
        record_timing(format!("生成并签名 INF（{target}）"), started);
        if rc < 0 {
            return InstallOutcome {
                target,
                ok: false,
                detail: format!("生成 INF 失败: {}", self.error_text(rc)),
            };
        }
        report(2, 4, &crate::i18n::tf("drv.step_bind_one", &[("target", &target)]));
        let inst = WdiOptionsInstallDriver {
            hwnd: std::ptr::null_mut(),
            install_filter_driver: 0,
            // 60 s 太长：设备安装若卡在"待重启"，用户会干等整整一分钟。
            // 15 s 足够正常的 PnP 安装，超时就报错让用户重试。
            pending_install_timeout: 15_000,
        };
        // SAFETY: 同上
        let started = Instant::now();
        let rc = unsafe { (self.install_driver)(info as *const _ as *mut _, dir_c.as_ptr(), inf_name.as_ptr(), &inst) };
        record_timing(format!("绑定设备（{target}）"), started);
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

/// libwdi 报出来的驱动名是否已经是 libusb 系（WinUSB / libusbK / libusb0）。
fn is_winusb_driver(driver: &str) -> bool {
    let driver = driver.to_ascii_lowercase();
    driver.contains("winusb") || driver.contains("libusb")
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

/// 以管理员身份重启自身执行驱动操作（结果由子进程写文件 + 弹框告知）。
pub fn relaunch_elevated(arg: &str) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| format!("获取自身路径失败: {e}"))?;
    let exe_w: Vec<u16> = exe.to_string_lossy().encode_utf16().chain(std::iter::once(0)).collect();
    let params_w: Vec<u16> = arg.encode_utf16().chain(std::iter::once(0)).collect();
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

/// 提升后的子进程入口：装驱动 → 回传结果 → 弹框告知 → 退出。
pub fn run_elevated_install_cli() {
    init_cli_i18n();
    let title = crate::i18n::t("drv.title_install");
    let (text, report) = run_with_progress(&title, 4, || match Libwdi::load() {
        Ok(lib) => {
            let summary = lib.install_winusb_for_android(3, Duration::from_secs(4));
            (install_text(&summary), summary.report())
        }
        Err(e) => (
            crate::i18n::tf("drv.libwdi_failed", &[("err", &e)]),
            DriverReport::failed(Op::Install, &e),
        ),
    });
    finish_cli(&text, &report);
}

/// 提升后的子进程入口：卸载本程序安装的驱动 → 回传结果 → 弹框告知 → 退出。
pub fn run_elevated_uninstall_cli() {
    init_cli_i18n();
    let title = crate::i18n::t("drv.title_uninstall");
    let (text, report) = run_with_progress(&title, 3, || match uninstall() {
        Ok(summary) => (uninstall_text(&summary), summary.report()),
        Err(e) => (
            crate::i18n::tf("drv.uninstall_failed", &[("err", &e)]),
            DriverReport::failed(Op::Uninstall, &e),
        ),
    });
    finish_cli(&text, &report);
}

/// 子进程入口的语言对齐。
///
/// 提权子进程不走 `app::run()`，没有那条初始化流程；不补这一步，
/// 弹窗永远用**系统语言**，而不是用户在托盘里选的语言。
fn init_cli_i18n() {
    crate::i18n::init();
    crate::i18n::set_active(&crate::config::load_language());
}

fn install_text(summary: &InstallSummary) -> String {
    use crate::i18n;
    let mut items = String::new();
    for outcome in &summary.outcomes {
        let key = if outcome.ok {
            "drv.item_ok"
        } else {
            "drv.item_failed"
        };
        items.push_str(&i18n::tf(
            key,
            &[("target", &outcome.target), ("detail", &outcome.detail)],
        ));
        items.push('\n');
    }
    let mut head = if summary.seen == 0 {
        // 只有预装时**绝不能**说"已绑定"：手机接口没绑上，链路照样缺驱动
        i18n::t("drv.no_device")
    } else if summary.all_bound() {
        i18n::tf("drv.all_bound", &[("seen", &summary.seen)])
    } else {
        i18n::tf(
            "drv.bound",
            &[
                ("ok", &summary.bound_ok()),
                ("total", &summary.outcomes.len()),
            ],
        )
    };
    head.push('\n');
    head.push_str(&items);

    if !summary.prestaged.is_empty() {
        head.push('\n');
        head.push_str(&i18n::tf(
            "drv.staged",
            &[
                ("ok", &summary.prestaged_ok()),
                ("total", &summary.prestaged.len()),
            ],
        ));
        head.push('\n');
        for outcome in summary.prestaged.iter().filter(|o| !o.ok) {
            head.push_str(&i18n::tf(
                "drv.item_failed",
                &[("target", &outcome.target), ("detail", &outcome.detail)],
            ));
            head.push('\n');
        }
    }

    if summary.seen == 0 {
        head.push('\n');
        head.push_str(&i18n::t("drv.ask_plug"));
    } else if summary.bound_ok() > 0 || summary.all_bound() {
        // 这条必须写进结果框：用户装完看不到"MTP 没了"，只会以为手机坏了
        head.push('\n');
        head.push_str(&i18n::t("drv.mtp_warning"));
    }
    head
}

fn uninstall_text(summary: &UninstallSummary) -> String {
    use crate::i18n;
    if summary.removed.is_empty() && summary.failures.is_empty() {
        return i18n::t("drv.nothing_to_remove");
    }
    let mut items = String::new();
    for name in &summary.removed {
        items.push_str(&i18n::tf("drv.removed_item", &[("name", name)]));
        items.push('\n');
    }
    for (name, err) in &summary.failures {
        items.push_str(&i18n::tf(
            "drv.remove_failed_item",
            &[("name", name), ("err", err)],
        ));
        items.push('\n');
    }
    let hint = if summary.removed.is_empty() {
        // 一个都没删掉：别去劝用户插拔手机，问题在权限/占用
        i18n::t("drv.try_admin")
    } else {
        i18n::t("drv.replug")
    };
    let summary_line = i18n::tf(
        "drv.uninstall_summary",
        &[
            ("ok", &summary.removed.len()),
            ("total", &(summary.removed.len() + summary.failures.len())),
            ("files", &summary.cleaned_files),
        ],
    );
    format!("{summary_line}\n\n{items}\n{hint}")
}

/// 在工作线程里跑 `work`，主线程只负责进度窗与消息泵。
///
/// ⚠ 工作线程是硬要求：`wdi_install_driver` 一次要 39 s，跑在 UI 线程上
/// 窗口会被 Windows 标成"未响应"，用户就以为程序卡死了。
fn run_with_progress<T, F>(title: &str, total: usize, work: F) -> T
where
    T: Send + 'static,
    F: FnOnce() -> T + Send + 'static,
{
    let quiet = std::env::args().any(|a| a == "--quiet");
    let window = if quiet {
        None
    } else {
        crate::usb::progress::ProgressWindow::show(title, total)
    };
    let Some(window) = window else {
        // 没有窗口（--quiet 或建窗失败）：照常干活，进度仍然写文件
        return work();
    };
    let (tx, rx) = std::sync::mpsc::channel::<Progress>();
    let handle = std::thread::spawn(move || {
        set_progress_sink(Some(Box::new(move |progress: &Progress| {
            let _ = tx.send(progress.clone());
        })));
        let out = work();
        set_progress_sink(None);
        out
    });
    let started = Instant::now();
    while !handle.is_finished() {
        window.tick(&rx, started.elapsed());
        std::thread::sleep(Duration::from_millis(100));
    }
    window.tick(&rx, started.elapsed());
    drop(window);
    match handle.join() {
        Ok(out) => out,
        Err(payload) => std::panic::resume_unwind(payload),
    }
}

/// 子进程收尾：stderr / 日志文件 / 结果回传 / 弹框。
///
/// GUI 子系统进程没有控制台，结果必须落盘才可观测（也便于事后排查）。
fn finish_cli(text: &str, report: &DriverReport) {
    eprintln!("[USB/Driver] {text}");
    write_result(report);
    let timings = take_timings();
    let log_path = local_app_dir().join("usb_driver.log");
    if let Some(dir) = log_path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
    {
        use std::io::Write;
        let _ = writeln!(file, "--- {} ---\n{text}", report.op.name());
        if !timings.is_empty() {
            // 耗时明细只落盘（release 构建里主进程日志是编译期关闭的，
            // 这张表是唯一能看到"慢在哪一步"的地方）
            let _ = writeln!(file, "--- 耗时 ---\n{}", timings.join("\n"));
        }
    }
    // --quiet：脚本化/自动化测试时不要弹框（结果已经落盘 + 进主进程日志）
    if !std::env::args().any(|a| a == "--quiet") {
        // 装的时候没插手机也算"需要用户动手"，不能用成功色
        let needs_action = report.failed > 0
            || report.prestage_failed > 0
            || (report.op == Op::Install && report.seen == 0);
        let title = crate::i18n::t(match report.op {
            Op::Install => "drv.title_install",
            Op::Uninstall => "drv.title_uninstall",
        });
        crate::usb::progress::show_message(&title, text, !needs_action);
    }
}



#[cfg(test)]
mod tests {
    use super::*;

    /// 这些断言针对中文文案：固定语言，别跟着系统语言跑。
    fn zh() {
        crate::i18n::set_active("zh-CN");
    }

    /// 真实 `pnputil /enum-drivers` 输出的节选（块之间空行分隔）。
    const SAMPLE: &str = r#"Microsoft PnP Utility

Published Name:     oem118.inf
Original Name:      udp2cal_aoa_2d00.inf
Provider Name:      libwdi
Class Name:         USBDevice
Class GUID:         {88bae032-5a81-49f0-bc3d-a4ff138216d6}
Driver Version:     12/08/2026 0.0.0.0
Signer Name:        USB\VID_18D1&PID_2D00 (libwdi autogenerated)
Attributes:         Legacy
WHCP Version:       Unknown

Published Name:     oem5.inf
Original Name:      someother.inf
Provider Name:      Contoso

Published Name:     oem124.inf
Original Name:      udp2cal_winusb.inf
Provider Name:      libwdi
"#;

    #[test]
    fn parse_enum_keeps_published_and_original_names() {
        zh();
        let all = parse_enum(SAMPLE);
        assert_eq!(all.len(), 3);
        assert_eq!(all[0].published, "oem118.inf");
        assert_eq!(all[0].original, "udp2cal_aoa_2d00.inf");
        assert_eq!(all[1].published, "oem5.inf");
        assert_eq!(all[1].original, "someother.inf");
        assert_eq!(all[2].published, "oem124.inf");
        assert_eq!(all[2].original, "udp2cal_winusb.inf");
    }

    /// 标签随系统语言变化（中文 / 日文 / 英文都可能），解析只认 `*.inf` 值。
    #[test]
    fn parse_enum_ignores_localized_labels() {
        zh();
        let text = "发布名称:     oem7.inf\r\n原始名称:      udp2cal_winusb.inf\r\n提供程序名称:      libwdi\r\n\r\n";
        let all = parse_enum(text);
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].published, "oem7.inf");
        assert_eq!(all[0].original, "udp2cal_winusb.inf");
    }

    #[test]
    fn is_inf_token_accepts_only_inf_names() {
        zh();
        assert!(is_inf_token("oem118.inf"));
        assert!(is_inf_token("udp2cal_aoa_2d00.inf"));
        assert!(!is_inf_token("0.0.0.0"));
        assert!(!is_inf_token(".inf"));
        assert!(!is_inf_token("udp2cal.inf_amd64_1234"));
        assert!(!is_inf_token("winusb.inf,"));
    }

    #[test]
    fn footprint_matches_original_name_case_insensitively() {
        zh();
        let footprint = Footprint {
            packages: parse_enum(SAMPLE)
                .into_iter()
                .filter(|p| p.original.starts_with(INF_PREFIX))
                .collect(),
            error: None,
        };
        assert_eq!(footprint.count(), 2);
        assert!(footprint.has_original("UDP2CAL_AOA_2D00.INF"));
        assert!(!footprint.has_original("udp2cal_aoa_2d01.inf"));
    }

    #[test]
    fn result_file_round_trip() {
        zh();
        let report = DriverReport {
            op: Op::Uninstall,
            seen: 3,
            ok: 2,
            failed: 1,
            prestaged: 0,
            prestage_failed: 0,
            details: vec![
                "oem1.inf -> 已删除".to_string(),
                "oem2.inf -> 失败\n(设备占用)".to_string(),
            ],
        };
        let text = format_result(1699999999, &report);
        let (ts, parsed) = parse_result(&text).expect("结果文件应可解析");
        assert_eq!(ts, 1699999999);
        assert_eq!(parsed.op, Op::Uninstall);
        assert_eq!((parsed.seen, parsed.ok, parsed.failed), (3, 2, 1));
        // 明细里的换行必须被压平，否则 key=value 行会被截断
        assert_eq!(parsed.details.len(), 2);
        assert!(!parsed.details[1].contains('\n'));
    }

    #[test]
    fn garbage_result_is_rejected() {
        zh();
        assert!(parse_result("").is_none());
        assert!(parse_result("ts=1\nok=2\n").is_none());
        assert!(parse_result("op=bogus\nts=1\n").is_none());
    }

    fn outcome(target: &str, ok: bool) -> InstallOutcome {
        InstallOutcome {
            target: target.to_string(),
            ok,
            detail: if ok { "ok" } else { "denied" }.to_string(),
        }
    }

    /// 手机没插时只预装了包：文案不能说"已绑定"，否则用户按提示插上手机
    /// 启用链路只会看到「USB 缺驱动」（真机踩到过）。
    #[test]
    fn install_text_without_device_never_claims_bound() {
        zh();
        let summary = InstallSummary {
            seen: 0,
            outcomes: Vec::new(),
            prestaged: (0..6)
                .map(|pid| outcome(&format!("USB\\VID_18D1&PID_2D0{pid}"), true))
                .collect(),
        };
        let text = install_text(&summary);
        assert!(!text.contains("已绑定 WinUSB。"), "{text}");
        assert!(text.contains("未发现安卓设备"), "{text}");
        assert!(text.contains("AOA 预装包：6/6"), "{text}");
        assert!(text.contains("再点一次「安装 USB 驱动」"), "{text}");
    }

    #[test]
    fn install_text_reports_bound_interfaces_separately() {
        zh();
        let summary = InstallSummary {
            seen: 2,
            outcomes: vec![outcome("2d95:6012 MI_00", true), outcome("2d95:6012 MI_01", false)],
            prestaged: vec![outcome("USB\\VID_18D1&PID_2D00", true)],
        };
        let text = install_text(&summary);
        assert!(text.contains("1/2 个接口已绑定 WinUSB。"), "{text}");
        assert!(text.contains("AOA 预装包：1/1"), "{text}");
        // 结果框必须写明"要传文件请先卸载驱动"：装完 MTP 就没了
        assert!(text.contains("要传文件请先在托盘「卸载 USB 驱动」"), "{text}");
    }

    #[test]
    fn uninstall_text_says_nothing_to_remove() {
        zh();
        let text = uninstall_text(&UninstallSummary::default());
        assert!(text.contains("无需卸载"), "{text}");
    }

    #[test]
    fn uninstall_text_does_not_suggest_replug_when_nothing_removed() {
        zh();
        let summary = UninstallSummary {
            removed: Vec::new(),
            failures: vec![("oem1.inf".into(), "Access is denied.".into())],
            cleaned_files: 0,
        };
        let text = uninstall_text(&summary);
        assert!(!text.contains("请重新插拔手机"), "{text}");
        assert!(text.contains("管理员"), "{text}");
    }

    #[test]
    fn uninstall_text_lists_removed_and_failed() {
        zh();
        let summary = UninstallSummary {
            removed: vec!["oem1.inf".into()],
            failures: vec![("oem2.inf".into(), "设备占用".into())],
            cleaned_files: 2,
        };
        let text = uninstall_text(&summary);
        assert!(text.contains("已删除 1/2 个驱动包"), "{text}");
        assert!(text.contains("oem1.inf"), "{text}");
        assert!(text.contains("oem2.inf"), "{text}");
        assert!(text.contains("请重新插拔手机"), "{text}");
    }

    #[test]
    fn winusb_driver_name_detection() {
        zh();
        assert!(is_winusb_driver("WinUSB"));
        assert!(is_winusb_driver("winusb.inf"));
        assert!(is_winusb_driver("libusbK"));
        // 原厂驱动：绝不能被认成"已绑定"，否则永远不装
        assert!(!is_winusb_driver("WUDFWpdMtp"));
        assert!(!is_winusb_driver("USBSTOR"));
        assert!(!is_winusb_driver(""));
    }
}
