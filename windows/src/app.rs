//! 应用层：iced 状态、消息处理与启动编排。

use crate::audio;
use crate::config;
use crate::diag;
use crate::firewall;
use crate::i18n;
use crate::logf;
use crate::logger;
use crate::net;
use crate::power;
use crate::protocol;
use crate::session;
use crate::tray;
use crate::ui;
use crate::usb;
use iced::futures::SinkExt;
use iced::{Subscription, Task, Theme};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError};
use windows::Win32::System::Threading::CreateMutexW;
use windows::core::PCWSTR;

#[derive(Debug, Clone)]
pub(crate) enum Message {
    IpChanged(String),
    PortChanged(String),
    ToggleRunning,
    ToggleReverse(bool),
    ToggleAutoStart(bool),
    /// 托盘切换接收目标水位（ms）
    SetWaterTarget(u32),
    /// 托盘切换界面语言（空串 = 跟随系统）
    SetLanguage(String),
    /// 托盘切换 USB（AOA）链路开关
    SetUsbLink(bool),
    /// 托盘点击「启用 USB 链路」：由应用决定新状态（托盘不维护状态）
    ToggleUsbLink,
    /// USB 链路的异步状态回报（握手在阻塞线程里跑）
    UsbState(usb::aoa::LinkState),
    /// 托盘点「安装 USB 驱动」：绑定当前插着的手机接口 + 预装 AOA 包
    InstallUsbDriver,
    /// 托盘点「卸载 USB 驱动」：只删本程序装的包与自己的释放物
    UninstallUsbDriver,
    /// 驱动操作的结论（安装 / 卸载共用；文案只描述"刚才发生了什么"）
    UsbDriverReport(Result<usb::driver::DriverReport, String>),
    /// 驱动操作进行中的一句话进度（来自子进程写的进度文件）
    UsbDriverProgress(String),
    /// 驱动库痕迹探测结果（None = 本轮不可信，保留上一次状态）
    DriverState(Option<usb::driver::DriverUi>),
    StatusUpdate(StatusInfo),
    Disconnected,
    /// 引擎级失败（监听失败 / 音频初始化失败）：必须回到停止态并把原因显示出来
    EngineError(String),
    /// 未配对设备请求连接：必须由本机用户显式允许后才建立绑定。
    PairingRequest(PairingRequest),
    AllowPairing,
    DenyPairing,
    HideWindow,
    ShowWindow,
    Quit,
}

#[derive(Debug, Clone)]
pub(crate) struct StatusInfo {
    pub(crate) bitrate_kbps: f32,
    pub(crate) level_db: f32,
}

/// 未配对设备的连接请求。只包含本机需要展示、其余流程不需要的字段。
#[derive(Debug, Clone, Copy)]
pub(crate) struct PairingRequest {
    pub(crate) device_id: u64,
    pub(crate) addr: SocketAddr,
}

/// 提示行的语义级别。
/// 历史实现靠中文子串（"失败/无效/不能/断开/不是合法"）猜测配色，
/// 任何文案调整都会让颜色错位；改为在写入处显式声明。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NoticeLevel {
    Info,
    Error,
}

pub(crate) struct AppState {
    /// 会话级共享状态：绑定、抖动缓冲、反向发送、配对与音频统计。
    pub(crate) session: Arc<session::Session>,
    pub(crate) config: config::Config,
    pub(crate) ip_input: String,
    pub(crate) port_input: String,
    pub(crate) port_valid: bool,
    pub(crate) is_running: bool,
    pub(crate) connected: bool,
    /// 是否处于“已断开”而非“等待首次连接”（用于状态点文案）
    pub(crate) disconnected: bool,
    pub(crate) last_bitrate: f32,
    pub(crate) last_level_db: f32,
    /// 需要直接展示给用户的提示（错误 / 警告 / 断开原因）
    pub(crate) notice: String,
    /// 提示级别，决定配色
    pub(crate) notice_level: NoticeLevel,
    pub(crate) vb_cable_installed: bool,
    /// 底部广播地址文案：随当前语言生成一次，菜单切语言时更新。
    /// 重绘频率远高于语言切换，没必要每帧重新查表 + 格式化。
    pub(crate) footer_broadcast: String,
    pub(crate) last_toggle_instant: Instant,
    /// 上次写音频诊断日志的时间（30s 一次，避免刷盘）
    pub(crate) last_stats_log: Instant,
    pub(crate) reverse_enabled: bool,
    /// 待用户确认的配对请求（有值时显示模态框）
    pub(crate) pending_pair: Option<PairingRequest>,
    /// USB（AOA）链路开关（随配置持久化）
    pub(crate) usb_link: bool,
    /// 最近一次 USB 链路状态（托盘副项展示 + 日志）
    pub(crate) usb_state: usb::aoa::LinkState,
    /// USB 隧道（链路就绪时存在；Drop 会停线程）
    pub(crate) usb_tunnel: Option<usb::tunnel::TunnelHandle>,
    /// 驱动库里是否还有本程序装的包（决定「卸载 USB 驱动」是否出现）
    pub(crate) driver_installed: bool,
    /// 是否绑定过设备（决定「USB 链路」是否出现：没绑定就没有链路）
    pub(crate) driver_bound: bool,
    /// 驱动操作进行中：此间忽略链路回报，避免刚释放的设备又被抢回去
    pub(crate) driver_busy: bool,
}

pub(crate) fn run() -> Result<(), iced::Error> {
    // 尽早初始化落盘日志：后续所有失败路径都要能留下证据
    logger::init();
    // 隧道模块不依赖 crate::logf（要被自测 bin include），这里把日志接进落盘文件
    usb::tunnel::set_logger(Box::new(|msg: &str| logf!("{msg}")));
    // 任何线程 panic 都要落盘：GUI 子系统下 stderr 会被丢弃
    logger::install_panic_hook();
    i18n::init();
    logf!("[App] 启动 v{}", env!("CARGO_PKG_VERSION"));
    if let Some(p) = logger::path() {
        logf!("[App] 日志文件: {}", p.display());
    }

    // 配置先于单实例提示加载：重复启动的提示也要用用户已选的语言。
    // 只读语言，不触发设备 ID 的生成/落盘。
    i18n::set_active(&config::load_language());

    // SAFETY: 三处 `PCWSTR::from_raw` 的缓冲都是本作用域内的 `Vec<u16>`，
    // 以 `\0` 结尾且生命周期覆盖调用；`CreateMutexW` 句柄故意泄漏到进程结束
    // （单实例锁整个进程生命周期有效），不对其调用 `CloseHandle`。
    unsafe {
        let name: Vec<u16> = "UDP2CAL_SingleInstance_Mutex\0".encode_utf16().collect();
        let _ = CreateMutexW(None, true, PCWSTR::from_raw(name.as_ptr()));
        if GetLastError() == ERROR_ALREADY_EXISTS {
            // 已有实例在运行：不弹任何提示框，直接请求它自己弹出窗口。
            // 信号通道不可用（运行中的是旧版本、没有唤醒事件）时才回退
            // 到旧的裸激活——该路径会让 winit 可见性状态失同步，导致
            // 弹出后的窗口点"X"失效，仅作为兼容兜底。
            if !tray::signal_show_request() {
                logf!("[App] 唤醒事件不可用，回退为直接激活已有窗口");
                tray::focus_existing_window("UDP2CAL");
            }
            return Ok(());
        }
    }

    // 单实例检查通过后再接管电源：运行期保持系统唤醒、关闭 EcoQoS 降频，
    // 守卫持有到 main 结束（iced 事件循环退出）才恢复。
    let _power_guard = power::ProcessPowerGuard::acquire();

    // 唤醒事件要在任何耗时初始化之前建好：第二个实例可能在配置加载/
    // 音频初始化期间就启动并期望能通知到本实例。
    tray::create_show_request_event();

    let startup_cfg = config::Config::load();
    let session = session::Session::from_config(&startup_cfg);

    // 防火墙放行：限定到本程序 + 具体端口。失败必须可被用户看到，
    // 因此同步执行并把错误作为首条提示传入界面。
    let firewall_warning = firewall::add_firewall_rule(startup_cfg.listen_port as u16).err();
    if let Some(err) = &firewall_warning {
        logf!("[Firewall] {err}");
    }

    // P2P 系统初始化：广播线程与接收流共享同一个会话实例
    net::start_broadcast_listener(Arc::clone(&session));
    net::start_broadcast_state_machine(Arc::clone(&session));
    session::init_audio_worker(Arc::clone(&session));

    // 驱动库痕迹：菜单「安装 / 卸载 USB 驱动」的文案由它决定。
    // 探测只读（非提升也能跑），失败按"未安装"处理——最坏情况是多弹一次 UAC。
    let driver_ui = usb::driver::ui_state();
    logf!(
        "[USB/Driver] 启动探测：驱动库有包 = {}，已绑定设备 = {}",
        driver_ui.installed,
        driver_ui.bound
    );
    let (driver_installed, driver_bound) = (driver_ui.installed, driver_ui.bound);

    // 初始化图标
    let (icon_rgba, w, h) = tray::load_icon_rgba();

    // 系统托盘（失败不致命：降级为"关窗即退出"）
    let tray_icon = tray::install_tray(
        icon_rgba.clone(),
        w,
        h,
        tray::MenuState {
            water_target_ms: startup_cfg.resolved_water_target_ms(),
            language: &startup_cfg.language,
            usb_link: startup_cfg.usb_link != 0,
            driver_installed,
            driver_bound,
        },
    );
    let tray_ok = tray_icon.is_some();
    if !tray_ok {
        logf!("[Tray] 托盘不可用，降级为关闭窗口即退出");
    }

    // 首条提示：防火墙失败 / 托盘降级，二者可能同时出现
    let startup_notice: String = match (&firewall_warning, tray_ok) {
        (Some(err), false) => i18n::tf("notice.firewall_and_tray", &[("err", err)]),
        (Some(err), true) => err.clone(),
        (None, false) => i18n::t("notice.tray_unavailable"),
        (None, true) => String::new(),
    };

    // 主窗体
    let ui_session = Arc::clone(&session);
    let result = iced::application(
        move || {
            // 复用启动时已读出的配置：boot 是 `Fn`，克隆一份即可，
            // 避免再读一次注册表（两次读取之间配置理论上可能被外部改写）。
            let cfg = startup_cfg.clone();
            let now = Instant::now();
            // 先取出开关值：cfg 会被 move 进 AppState。
            // 没绑定过设备就没有链路可用，启动时强制关（不写回注册表：
            // 驱装好后仍按用户原来的开关生效）
            let usb_link_enabled = cfg.usb_link != 0 && driver_bound;
            let mut state = AppState {
                footer_broadcast: i18n::tf(
                    "footer.broadcast_addr",
                    &[("port", &protocol::DISCOVER_PORT)],
                ),
                session: Arc::clone(&ui_session),
                ip_input: cfg.listen_ip.clone(),
                port_input: cfg.listen_port.to_string(),
                port_valid: true,
                is_running: false,
                connected: false,
                disconnected: false,
                last_bitrate: 0.0,
                last_level_db: -60.0,
                notice: startup_notice.clone(),
                notice_level: if firewall_warning.is_some() || !tray_ok {
                    NoticeLevel::Error
                } else {
                    NoticeLevel::Info
                },
                vb_cable_installed: audio::detect_vb_cable(),
                reverse_enabled: cfg.reverse_enabled != 0,
                config: cfg,
                last_toggle_instant: now,
                last_stats_log: now,
                pending_pair: None,
                usb_link: usb_link_enabled,
                usb_state: usb::aoa::LinkState::Disabled,
                usb_tunnel: None,
                driver_installed,
                driver_bound,
                driver_busy: false,
            };
            // 无人值守启动：UDP2CAL_AUTOSTART=1 时直接进入运行态（自动化测试 /
            // 托盘常驻场景），等价于用户点一次"开始"。核心态与 UI 消息路径一致。
            if std::env::var_os("UDP2CAL_AUTOSTART").is_some_and(|v| v != "0") {
                ui_session.set_running(true);
                ui_session.reset_to_ready();
                state.is_running = true;
                logf!("[App] UDP2CAL_AUTOSTART 生效：已自动进入运行态");
            }
            // 配置里启用过 USB 链路：启动即在后台枚举/握手，不阻塞窗口首帧
            let boot_task = if state.usb_link {
                logf!("[USB] 配置已启用 USB 链路：启动时自动枚举/握手");
                state.usb_state = usb::aoa::LinkState::Probing;
                tray::set_usb_status(&i18n::t("usb.probing"));
                usb_probe_task()
            } else {
                Task::none()
            };
            (state, boot_task)
        },
        AppState::update,
        AppState::view,
    )
    .title("UDP2CAL")
    .subscription(AppState::subscription)
    .default_font(iced::Font::with_name("Microsoft YaHei"))
    .theme(Theme::Dark)
    .window(iced::window::Settings {
        // ⚠ 此尺寸是精心设计的视觉尺寸，请勿修改。
        // 320×290 客户区 + 1px 边框 + 标题栏，成品窗口恰好是 322×322 的完美正方形；
        // 任何改动都会破坏这个正方形比例。
        size: iced::Size::new(320.0, 290.0),
        position: iced::window::Position::Centered,
        resizable: false,
        // 托盘不可用时必须让 X 真正退出：否则窗口隐藏后再也唤不回来，
        // 进程会变成只能从任务管理器结束的幽灵进程。
        exit_on_close_request: !tray_ok,
        icon: iced::window::icon::from_rgba(icon_rgba, w, h).ok(),
        ..Default::default()
    })
    .run();

    drop(tray_icon);
    result
}

/// USB 链路的异步探测：握手会 sleep 等重枚举，必须离开 UI 线程。
fn usb_probe_task() -> Task<Message> {
    Task::perform(tokio::task::spawn_blocking(usb::aoa::bring_up), |result| {
        Message::UsbState(
            result.unwrap_or_else(|e| usb::aoa::LinkState::Failed(format!("USB 线程异常: {e}"))),
        )
    })
}

/// 链路状态 → 展示文案（托盘副项 / 窗口提示共用同一份翻译）。
fn usb_status_text(state: &usb::aoa::LinkState) -> String {
    use usb::aoa::LinkState as S;
    match state {
        S::Disabled => i18n::t("usb.idle"),
        S::Probing => i18n::t("usb.probing"),
        S::Linked { pid, ep_in, ep_out } => {
            let (pid, ep_in, ep_out) = (
                format!("{pid:04x}"),
                format!("{ep_in:02x}"),
                format!("{ep_out:02x}"),
            );
            i18n::tf(
                "usb.linked",
                &[("pid", &pid), ("ep_in", &ep_in), ("ep_out", &ep_out)],
            )
        }
        S::NoDevice => i18n::t("usb.no_device"),
        S::NoDriver => i18n::t("usb.no_driver"),
        S::Failed(err) => i18n::tf("usb.failed", &[("err", err)]),
    }
}

/// 等提权子进程干活：边等边把进度喂给托盘，最后交回结果。
///
/// `ShellExecuteW` 拿不到子进程输出，进度/结果只能靠文件回传；`requested_at`
/// 保证读到的不是上一次留下的结果（启动前已清空文件，这里是双保险）。
fn driver_wait_stream(requested_at: u64) -> impl iced::futures::Stream<Item = Message> + use<> {
    iced::stream::channel(
        8,
        move |mut output: iced::futures::channel::mpsc::Sender<Message>| async move {
            let deadline = Instant::now() + Duration::from_secs(300);
            let mut last_progress = String::new();
            loop {
                tokio::time::sleep(Duration::from_millis(500)).await;
                if let Some(progress) = usb::driver::read_progress()
                    && progress.text != last_progress
                {
                    last_progress = progress.text.clone();
                    if output.send(Message::UsbDriverProgress(progress.text)).await.is_err() {
                        return;
                    }
                }
                if let Some((ts, report)) = usb::driver::read_result()
                    && ts >= requested_at
                {
                    let _ = output.send(Message::UsbDriverReport(Ok(report))).await;
                    return;
                }
                if Instant::now() > deadline {
                    let _ = output
                        .send(Message::UsbDriverReport(Err(i18n::t(
                            "usb.driver_result_timeout",
                        ))))
                        .await;
                    return;
                }
            }
        },
    )
}

/// 重新探测驱动库状态。放在后台线程：`pnputil /enum-drivers` 要一两百毫秒，
/// 不能让 UI 线程等它。
fn probe_driver_state() -> Task<Message> {
    Task::perform(
        tokio::task::spawn_blocking(usb::driver::ui_state),
        |result| Message::DriverState(result.ok()),
    )
}

/// 驱动库痕迹的周期探测：用户可能用 pnputil / 别的工具在外部增删驱动，
/// 菜单文案必须跟着真实状态走。只读文件仓目录，几毫秒，不调 pnputil。
fn driver_watch_stream(_key: &&'static str) -> impl iced::futures::Stream<Item = Message> + use<> {
    iced::stream::channel(
        2,
        |mut output: iced::futures::channel::mpsc::Sender<Message>| async move {
            loop {
                tokio::time::sleep(Duration::from_secs(15)).await;
                if let Err(e) = output.try_send(Message::DriverState(Some(
                    usb::driver::ui_state(),
                ))) && e.is_disconnected()
                {
                    break;
                }
            }
        },
    )
}

/// USB 链路看门狗：启用 USB 时每 2 秒确认配件设备是否还在。
///
/// 拔线（或 ROM 把设备踢回 MTP）后 `18d1:2d0x` 会从 USB 列表消失，但隧道线程
/// 只会持续报"读失败"，不会自己恢复。这里发现设备消失就重新握手——手机一旦
/// 重新插上，`bring_up` 会把 MTP 设备切回配件模式并重建隧道。
fn usb_watch_stream(enabled: &bool) -> impl iced::futures::Stream<Item = Message> + use<> {
    let enabled = *enabled;
    iced::stream::channel(
        4,
        move |mut output: iced::futures::channel::mpsc::Sender<Message>| async move {
            if !enabled {
                return;
            }
            loop {
                tokio::time::sleep(Duration::from_secs(2)).await;
                // 设备仍在：什么都不做（隧道自己会处理短时静默）
                if usb::aoa::accessory_present() {
                    continue;
                }
                logf!("[USB] 配件设备已消失（拔线 / ROM 踢回 MTP），尝试重新握手");
                let state = tokio::task::spawn_blocking(usb::aoa::bring_up)
                    .await
                    .unwrap_or_else(|e| {
                        usb::aoa::LinkState::Failed(format!("USB 看门狗线程异常: {e}"))
                    });
                if output.send(Message::UsbState(state)).await.is_err() {
                    break;
                }
                // 握手失败（比如线还没插回来）时退避，避免 2 秒一次刷日志
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        },
    )
}

impl AppState {
    /// 让手机端开始采集（USB 链路专属）。
    /// 失败只记日志：USB 控制通道不可用时用户仍可手动在手机上点「启动」。
    fn nudge_phone_start(&self) {
        let Some(tunnel) = &self.usb_tunnel else {
            return;
        };
        match tunnel.send_control(1) {
            Ok(()) => logf!("[USB] 已通知手机端开始采集"),
            Err(e) => logf!("[USB] 通知手机端开始采集失败（可手动在手机点启动）: {e}"),
        }
    }

    /// 保存配置，失败必须留证据。
    ///
    /// 注册表写入可能被杀毒软件/组策略拦截。用 `let _ =` 吞掉错误会让用户
    /// 以为设置已持久化：重启后配置静默回退，而日志里没有任何线索。为此把
    /// 错误写进日志并提示用户（回滚语义由各调用点自己决定，这里不改配置值）。
    ///
    /// 返回是否保存成功。调用方**只在成功时**才能清空 `notice`：否则刚写的
    /// “配置保存失败”提示会被紧接着的 `notice.clear()` 抹掉，用户什么也看不到。
    fn persist_config(&mut self) -> bool {
        match self.config.save() {
            Ok(()) => true,
            Err(e) => {
                logf!("[Config] 保存配置失败: {e}");
                self.notice = i18n::tf("notice.config_save_failed", &[("err", &e)]);
                self.notice_level = NoticeLevel::Error;
                false
            }
        }
    }

    /// 配置保存成功后清理提示行：只清掉 Info 级提示。
    ///
    /// 防火墙规则添加失败等 Error 提示不能因为一次成功的配置保存就消失：
    /// 入站仍被拦截，而 release 构建没有控制台，用户将没有任何线索。
    fn clear_info_notice(&mut self) {
        if self.notice_level != NoticeLevel::Error {
            self.notice.clear();
        }
    }

    /// 回到停止态：复位会话与所有随运行态变化的界面字段。
    ///
    /// `disable_reverse` 保留 ToggleRunning 的额外副作用；提示行由调用方
    /// 按各自语义处理（停止时只清 Info 提示、引擎错误时写入错误文本）。
    fn reset_to_stopped(&mut self, disable_reverse: bool) {
        self.session.set_running(false);
        if disable_reverse {
            self.session.set_reverse_enabled(false);
        }
        self.session.reset_to_ready();
        self.is_running = false;
        self.pending_pair = None;
        self.session.clear_pairing_prompt();
        self.reset_connection_stats();
        // 通知手机端停止采集（仅 USB 链路；UDP 模式没有这条控制通道）
        if let Some(tunnel) = &self.usb_tunnel {
            match tunnel.send_control(0) {
                Ok(()) => logf!("[USB] 已通知手机端停止采集"),
                Err(e) => logf!("[USB] 通知手机端停止失败: {e}"),
            }
        }
    }

    /// 连接状态与瞬时统计归零（启动/停止/引擎错误三条路径共用）。
    fn reset_connection_stats(&mut self) {
        self.connected = false;
        self.disconnected = false;
        self.last_bitrate = 0.0;
        self.last_level_db = -60.0;
    }

    /// 安装 / 卸载的公共前半段：先释放设备，再提权执行。
    ///
    /// 两个动作各自独立，不做"一个菜单项按状态切换"——那样在
    /// 「已预装包、但新插的手机尚未绑定」的状态下只剩卸载入口，
    /// 用户无法补绑定（真机踩到过）。
    fn start_driver_op(&mut self, op: usb::driver::Op) -> Task<Message> {
        if self.driver_busy {
            logf!("[USB/Driver] 忽略点击：上一次驱动操作还在进行");
            let text = i18n::t("usb.driver_busy");
            tray::set_usb_status(&text);
            self.notice = text;
            self.notice_level = NoticeLevel::Info;
            return Task::none();
        }
        // 必须先释放设备：libusb 句柄占着时 pnputil 会拒绝卸载；
        // 安装同理，设备被占着绑定会失败。关链路也顺手停掉看门狗。
        if self.usb_link {
            logf!("[USB/Driver] 先停用 USB 链路以释放设备");
            let _ = self.update(Message::SetUsbLink(false));
        }
        self.driver_busy = true;
        let running = i18n::t(match op {
            usb::driver::Op::Install => "usb.driver_running",
            usb::driver::Op::Uninstall => "usb.driver_uninstalling",
        });
        logf!("[USB/Driver] 开始 {}：{running}", op.name());
        tray::set_usb_status(&running);
        self.notice = running;
        self.notice_level = NoticeLevel::Info;

        // 驱动操作**永远**交给独立子进程执行（已提权时 runas 不再弹 UAC）：
        // 这样进度窗与结果框一定跟着真正干活的那个进程出现，
        // 而不是"主进程提权就静默跑完"。ShellExecuteW 拿不到子进程输出，
        // 进度与结果只能靠落盘文件回传（启动前清空，避免读到上一次的）。
        usb::driver::clear_result();
        usb::driver::clear_progress();
        let requested_at = usb::driver::now_secs();
        match usb::driver::relaunch_elevated(op.cli_arg()) {
            Ok(()) => {
                logf!("[USB/Driver] 已请求提权执行 {}（UAC）", op.name());
                let text = i18n::t(match op {
                    usb::driver::Op::Install => "usb.driver_uac",
                    usb::driver::Op::Uninstall => "usb.driver_uninstall_uac",
                });
                tray::set_usb_status(&text);
                self.notice = text;
                self.notice_level = NoticeLevel::Info;
                Task::stream(driver_wait_stream(requested_at))
            }
            Err(e) => {
                self.driver_busy = false;
                logf!("[USB/Driver] 提权失败: {e}");
                self.notice = i18n::tf("usb.failed", &[("err", &e)]);
                self.notice_level = NoticeLevel::Error;
                probe_driver_state()
            }
        }
    }

    /// 应用一次探测结果：两件事都可能变，且都会改变菜单结构
    /// （「卸载」看 installed，「USB 链路」看 bound），所以要整份重建。
    fn apply_driver_state(&mut self, state: usb::driver::DriverUi) {
        let changed = state.installed != self.driver_installed || state.bound != self.driver_bound;
        logf!(
            "[USB/Driver] 状态: 有包 {} -> {}，已绑定 {} -> {}",
            self.driver_installed,
            state.installed,
            self.driver_bound,
            state.bound
        );
        self.driver_installed = state.installed;
        self.driver_bound = state.bound;
        if !state.bound && self.usb_link {
            // 没有绑定就没有链路：强制关掉，别让开关撒谎
            logf!("[USB/Driver] 未绑定设备，停用 USB 链路");
            let _ = self.update(Message::SetUsbLink(false));
        }
        if changed {
            tray::refresh_menu(tray::MenuState {
                water_target_ms: self.config.resolved_water_target_ms(),
                language: &self.config.language,
                usb_link: self.usb_link,
                driver_installed: self.driver_installed,
                driver_bound: self.driver_bound,
            });
        }
    }

    /// 操作结论 → 提示文案（描述"刚才发生了什么"；菜单文字另由真实状态决定）。
    fn driver_report_text(&self, report: &usb::driver::DriverReport) -> (String, NoticeLevel) {
        use usb::driver::Op;
        match report.op {
            Op::Install => {
                // 没枚举到设备时只可能预装了 AOA 驱动包——那不能让手机接口可用，
                // 绝不能报成功（否则用户插上手机启用链路只会看到「缺驱动」）
                if report.seen == 0 {
                    let key = if report.prestaged > 0 {
                        "usb.driver_no_device_prestaged"
                    } else {
                        "usb.driver_none"
                    };
                    return (i18n::t(key), NoticeLevel::Error);
                }
                if report.ok == 0 && report.failed == 0 {
                    // 有设备但都已绑定 ≠ 没插手机：文案必须区分，否则用户会以为驱动没装上
                    let seen = report.seen.to_string();
                    return (
                        i18n::tf("usb.driver_all_bound", &[("seen", &seen)]),
                        NoticeLevel::Info,
                    );
                }
                let ok = report.ok.to_string();
                let total = (report.ok + report.failed).to_string();
                (
                    i18n::tf("usb.driver_done", &[("ok", &ok), ("total", &total)]),
                    if report.failed == 0 {
                        NoticeLevel::Info
                    } else {
                        NoticeLevel::Error
                    },
                )
            }
            Op::Uninstall => {
                if report.ok == 0 && report.failed == 0 {
                    return (i18n::t("usb.driver_nothing_to_remove"), NoticeLevel::Info);
                }
                if report.failed == 0 {
                    let n = report.ok.to_string();
                    (
                        i18n::tf("usb.driver_uninstalled", &[("n", &n)]),
                        NoticeLevel::Info,
                    )
                } else {
                    let ok = report.ok.to_string();
                    let failed = report.failed.to_string();
                    (
                        i18n::tf(
                            "usb.driver_uninstall_partial",
                            &[("ok", &ok), ("failed", &failed)],
                        ),
                        NoticeLevel::Error,
                    )
                }
            }
        }
    }

    fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::IpChanged(s) => {
                self.ip_input = s;
                Task::none()
            }
            Message::PortChanged(s) => {
                self.port_input = s;
                self.port_valid =
                    self.port_input.parse::<u16>().is_ok() || self.port_input.is_empty();
                Task::none()
            }
            Message::ToggleAutoStart(enabled) => {
                // 写入失败必须回滚开关并告知用户，避免"开关假亮"
                match self.config.set_auto_start(enabled) {
                    Ok(()) => {
                        if self.persist_config() {
                            self.clear_info_notice();
                        }
                    }
                    Err(e) => {
                        self.notice = e;
                        self.notice_level = NoticeLevel::Error;
                    }
                }
                Task::none()
            }
            Message::ToggleReverse(enabled) => {
                // 运行中不可更改
                if self.is_running {
                    return Task::none();
                }
                self.reverse_enabled = enabled;
                self.session.set_reverse_enabled(enabled);
                self.config.set_reverse_enabled(enabled);
                self.persist_config();
                Task::none()
            }
            Message::SetWaterTarget(ms) => {
                self.config.water_target_ms = ms;
                if self.persist_config() {
                    self.clear_info_notice();
                }
                // 解码线程每轮读取该原子值，运行中也能立即换目标
                self.session.set_water_target_ms(ms);
                Task::none()
            }
            Message::SetLanguage(code) => {
                self.config.language = code;
                i18n::set_active(&self.config.language);
                // 语言变了，缓存的底部文案必须同步刷新（构造时已设置过语言）。
                self.footer_broadcast = i18n::tf(
                    "footer.broadcast_addr",
                    &[("port", &protocol::DISCOVER_PORT)],
                );
                if self.persist_config() {
                    self.clear_info_notice();
                }
                tray::refresh_menu(tray::MenuState {
                    water_target_ms: self.config.resolved_water_target_ms(),
                    language: &self.config.language,
                    usb_link: self.usb_link,
                    driver_installed: self.driver_installed,
                    driver_bound: self.driver_bound,
                });
                Task::none()
            }
            Message::ToggleUsbLink => {
                let next = !self.usb_link;
                logf!("[USB] 托盘请求切换链路: {} -> {}", self.usb_link, next);
                return self.update(Message::SetUsbLink(next));
            }
            Message::SetUsbLink(enabled) => {
                self.usb_link = enabled;
                self.config.usb_link = if enabled { 1 } else { 0 };
                if !self.persist_config() {
                    // 落盘失败不影响本次生效，错误提示已在 persist_config 里写好
                    logf!("[USB] 链路开关状态未能写入注册表");
                }
                // 只同步开关项文字，不重建整份菜单（重建会让托盘对象换新）
                tray::set_usb_link_state(self.usb_link);
                if !enabled {
                    // 必须真的拆掉隧道：只改状态会留下"显示未启用但音频还在走 USB"
                    self.usb_tunnel = None;
                    self.usb_state = usb::aoa::LinkState::Disabled;
                    tray::set_usb_status(&i18n::t("usb.idle"));
                    logf!("[USB] 链路已关闭（隧道线程已停止）");
                    return Task::none();
                }
                self.usb_state = usb::aoa::LinkState::Probing;
                tray::set_usb_status(&i18n::t("usb.probing"));
                logf!("[USB] 开始枚举/握手（后台线程）");
                usb_probe_task()
            }
            Message::UsbState(state) => {
                // 驱动操作期间不接受链路回报：安装/卸载会让设备重枚举，
                // 此时拉起握手等于把刚释放的设备又抢回来（pnputil 会报 in use）。
                if self.driver_busy {
                    logf!("[USB] 驱动操作进行中，忽略链路状态回报");
                    return Task::none();
                }
                // 迟到的握手回报：链路已经关了（可能是驱动操作刚把设备释放掉），
                // 此时再拉起隧道会让"已停用"的链路偷偷跑起来。
                if !self.usb_link && !matches!(state, usb::aoa::LinkState::Disabled) {
                    logf!("[USB] 链路已停用，丢弃迟到的状态回报");
                    return Task::none();
                }
                let text = usb_status_text(&state);
                logf!("[USB] {text}");
                tray::set_usb_status(&text);
                if matches!(state, usb::aoa::LinkState::NoDriver) {
                    // 缺驱动是唯一"点一下就能修好"的失败：提示里必须给出这一步，
                    // 否则用户只会看到托盘一行「USB: 缺少 WinUSB 驱动」
                    self.notice = i18n::t("usb.no_driver_notice");
                    self.notice_level = NoticeLevel::Error;
                }
                // 链路就绪则起虚拟 UDP 隧道；链路失效则拆掉隧道（Drop 里 join 线程）
                match &state {
                    usb::aoa::LinkState::Linked { .. } => {
                        self.usb_tunnel = None;
                        match usb::aoa::open_linked() {
                            Ok(link) => {
                                let listen = self.config.listen_port as u16;
                                match usb::tunnel::spawn(Arc::new(link), listen) {
                                    Ok(handle) => {
                                        logf!("[USB] 隧道已启动（应用端口 {listen}）");
                                        self.usb_tunnel = Some(handle);
                                        // 链路晚于「启动」就绪：补发一条启动指令
                                        if self.is_running {
                                            self.nudge_phone_start();
                                        }
                                    }
                                    Err(e) => {
                                        logf!("[USB] 隧道启动失败: {e}");
                                        self.notice = i18n::tf("usb.failed", &[("err", &e)]);
                                        self.notice_level = NoticeLevel::Error;
                                    }
                                }
                            }
                            Err(e) => {
                                logf!("[USB] 重新打开链路失败: {e}");
                                self.notice = i18n::tf("usb.failed", &[("err", &e)]);
                                self.notice_level = NoticeLevel::Error;
                            }
                        }
                    }
                    _ => self.usb_tunnel = None,
                }
                if matches!(state, usb::aoa::LinkState::Failed(_)) {
                    // 失败要让用户在窗口里也看到，而不是只在托盘副项里
                    self.notice = text.clone();
                    self.notice_level = NoticeLevel::Error;
                }
                self.usb_state = state;
                Task::none()
            }
            Message::InstallUsbDriver => self.start_driver_op(usb::driver::Op::Install),
            Message::UninstallUsbDriver => self.start_driver_op(usb::driver::Op::Uninstall),
            Message::DriverState(state) => {
                // 驱动操作进行中不采信周期探测：删到一半会让菜单乱跳
                if !self.driver_busy && let Some(state) = state {
                    self.apply_driver_state(state);
                }
                Task::none()
            }
            Message::UsbDriverProgress(text) => {
                logf!("[USB/Driver] {text}");
                tray::set_usb_status(&text);
                self.notice = text;
                self.notice_level = NoticeLevel::Info;
                Task::none()
            }
            Message::UsbDriverReport(result) => {
                self.driver_busy = false;
                let mut auto_enable_link = false;
                match result {
                    Ok(report) => {
                        for detail in &report.details {
                            logf!("[USB/Driver] {detail}");
                        }
                        logf!(
                            "[USB/Driver] {} 结束: ok={} failed={}",
                            report.op.name(),
                            report.ok,
                            report.failed
                        );
                        let (text, level) = self.driver_report_text(&report);
                        tray::set_usb_status(&text);
                        self.notice = text;
                        self.notice_level = level;
                        // 装成功（真的绑上了设备）→ 链路默认开启，不用用户再点一次
                        auto_enable_link = report.op == usb::driver::Op::Install
                            && report.ok > 0
                            && !self.usb_link;
                    }
                    Err(e) => {
                        logf!("[USB/Driver] 操作失败: {e}");
                        self.notice = i18n::tf("usb.failed", &[("err", &e)]);
                        self.notice_level = NoticeLevel::Error;
                    }
                }
                // 菜单与文案都以驱动库的真实状态收尾，不记忆"刚才做了什么"
                let mut tasks = vec![probe_driver_state()];
                if auto_enable_link {
                    logf!("[USB/Driver] 驱动已就绪，默认启用 USB 链路");
                    tasks.push(self.update(Message::SetUsbLink(true)));
                }
                Task::batch(tasks)
            }
            Message::ToggleRunning => {
                if self.last_toggle_instant.elapsed() < Duration::from_millis(200) {
                    return Task::none();
                }
                self.last_toggle_instant = Instant::now();

                if self.is_running {
                    self.reset_to_stopped(true);
                    self.clear_info_notice();
                } else {
                    let port: u16 = match self.port_input.parse() {
                        Ok(p) => p,
                        Err(_) => {
                            self.notice = i18n::t("notice.port_invalid");
                            self.notice_level = NoticeLevel::Error;
                            return Task::none();
                        }
                    };
                    if port == 0 {
                        self.notice = i18n::t("notice.port_zero");
                        self.notice_level = NoticeLevel::Error;
                        return Task::none();
                    }
                    // 44043 是常驻发现服务的绑定端口：监听它必定冲突，
                    // 而且坏端口一旦落盘，之后每次启动都会失败。
                    if port == protocol::DISCOVER_PORT {
                        self.notice = i18n::tf("notice.port_reserved", &[("port", &port)]);
                        self.notice_level = NoticeLevel::Error;
                        return Task::none();
                    }
                    // 监听地址必须是本机地址；空/非法值会让 bind 直接失败
                    let ip = self.ip_input.trim().to_string();
                    if ip.is_empty() {
                        self.notice = i18n::t("notice.ip_empty");
                        self.notice_level = NoticeLevel::Error;
                        return Task::none();
                    }
                    if ip.parse::<std::net::IpAddr>().is_err() && ip != "localhost" {
                        self.notice = i18n::tf("notice.ip_invalid", &[("ip", &ip)]);
                        self.notice_level = NoticeLevel::Error;
                        return Task::none();
                    }

                    // 端口变化必须先落实防火墙规则，再提交配置/启动监听。
                    // 旧实现异步执行并丢弃错误：非管理员时新端口被永久静默阻断，
                    // 而界面显示启动成功。失败则保留旧端口并明确提示。
                    let old_port = self.config.listen_port;
                    // 本次启动实际遇到的防火墙错误。只有它需要压过“启动成功
                    // 清空提示”的旧逻辑：入站仍被拦截，release 无日志。
                    let mut firewall_error: Option<String> = None;
                    if port as u32 != old_port {
                        if let Err(err) = firewall::add_firewall_rule(port) {
                            logf!("[Firewall] 端口 {port} 规则添加失败: {err}");
                            // add 会先删旧规则；失败时尽量把旧端口的规则补回去。
                            let restore = u16::try_from(old_port)
                                .ok()
                                .filter(|p| *p != 0)
                                .map(firewall::add_firewall_rule)
                                .transpose()
                                .err();
                            self.notice = match restore {
                                Some(re) => i18n::tf(
                                    "notice.firewall_restore_failed",
                                    &[("port", &port), ("old_port", &old_port), ("re", &re)],
                                ),
                                None => i18n::tf(
                                    "notice.firewall_failed",
                                    &[("port", &port), ("old_port", &old_port), ("err", &err)],
                                ),
                            };
                            self.notice_level = NoticeLevel::Error;
                            self.port_input = old_port.to_string();
                            return Task::none();
                        }
                    } else if let Err(err) = firewall::add_firewall_rule(port) {
                        // 同端口也要重试：上次启动/添加可能失败，或规则被组策略
                        // 清理。add_firewall_rule 先删后加，重复调用是幂等的。
                        // 失败不阻止启动（与启动路径一致），但提示必须保留到用户
                        // 看到——不能被随后的 persist 成功清掉。
                        logf!("[Firewall] 端口 {port} 规则重试失败: {err}");
                        firewall_error = Some(err);
                    }

                    self.config.listen_ip = ip;
                    self.config.listen_port = port as u32;
                    let saved = self.persist_config();
                    self.session.set_listen_port(port as u32);

                    // 上次音频初始化失败过则重试一次（例如用户刚装好 VB-Cable）
                    if matches!(
                        self.session.audio_state(),
                        session::AudioInitState::DecoderFailed
                            | session::AudioInitState::DeviceFailed
                    ) {
                        session::init_audio_worker(Arc::clone(&self.session));
                    }

                    self.session.set_running(true);
                    self.session.reset_to_ready();
                    self.is_running = true;
                    self.reset_connection_stats();
                    if saved {
                        match firewall_error {
                            Some(err) => {
                                self.notice = err;
                                self.notice_level = NoticeLevel::Error;
                            }
                            None => self.notice.clear(),
                        }
                    }
                    self.vb_cable_installed = audio::detect_vb_cable();
                    // 应用反向串流设置到全局
                    self.session.set_reverse_enabled(self.reverse_enabled);
                    // USB 链路在跑就顺带把手机端也叫起来（用户不必再去手机点一次「启动」）
                    self.nudge_phone_start();
                }
                Task::none()
            }
            Message::StatusUpdate(info) => {
                // 停止后接收任务可能还有一条已在途的统计：不能把码率/电平
                // 写回“已停止”的界面。DeviceFailed 自检也只在运行态有意义。
                if !self.is_running {
                    return Task::none();
                }
                // 解码线程重建输出流失败会置 DeviceFailed；此时必须停表并提示，
                // 不能维持“运行中”假象（played/设备时钟已冻结，永远无声）。
                if self.session.audio_state() == session::AudioInitState::DeviceFailed {
                    return self.update(Message::EngineError(
                        i18n::t("engine.audio_stream_failed"),
                    ));
                }
                // 「已连接」= 控制面绑定存在。规范 6.4 明确保活只看控制面，
                // 不得用"是否收到 RTP"判断存活；历史实现只在 bitrate>0 时置真、
                // 从不置假，导致 RTP 停止后码率归零而界面仍显示已连接。
                let bound = self.session.p2p().is_busy();
                if bound != self.connected {
                    self.connected = bound;
                    if bound {
                        // 音频真正流动起来后清掉历史错误与断开标记。
                        // 只清 Info：配置保存失败等 Error 提示必须保留，
                        // 否则用户重启后发现端口/开关静默回退且无线索。
                        if self.notice_level == NoticeLevel::Info {
                            self.notice.clear();
                        }
                        self.disconnected = false;
                    } else if self.is_running {
                        self.last_bitrate = 0.0;
                        self.last_level_db = -60.0;
                        self.disconnected = true;
                    }
                }
                self.last_bitrate = info.bitrate_kbps;
                self.last_level_db = info.level_db;
                // 诊断：每 30s 落一次盘（音频计数器 + RTP/抖动缓冲计数器）
                if self.last_stats_log.elapsed() >= Duration::from_secs(30) {
                    self.last_stats_log = Instant::now();
                    diag::log_periodic_stats(&self.session);
                }
                Task::none()
            }
            Message::Disconnected => {
                if self.is_running && self.connected {
                    self.connected = false;
                    self.last_bitrate = 0.0;
                    self.last_level_db = -60.0;
                    // 只更新顶部状态点（● 已断开），底部提示行不再重复同一信息
                    self.disconnected = true;
                }
                Task::none()
            }
            Message::EngineError(msg) => {
                // 引擎级失败：必须回到停止态，否则界面会一直"假运行"
                self.reset_to_stopped(false);
                self.notice = msg;
                self.notice_level = NoticeLevel::Error;
                Task::none()
            }
            Message::PairingRequest(req) => {
                // 停止后迟到的配对请求：不弹窗、不写配对。同时释放控制面的
                // 提示槽，避免下次启动时该设备因 prompted != 0 永远被 Ignore。
                if !self.is_running {
                    self.pending_pair = None;
                    self.session.clear_pairing_prompt();
                    return Task::none();
                }
                if self.pending_pair.is_none() {
                    logf!(
                        "[P2P] 未配对设备 {:016x}（{}）请求连接，等待本机确认",
                        req.device_id,
                        req.addr.ip()
                    );
                    self.pending_pair = Some(req);
                } else {
                    // UI 已有待确认弹窗时丢弃新请求，但必须释放控制面的提示槽：
                    // 该槽已属于这个被丢弃的请求，不清会让后续设备永远 Ignore。
                    self.session.clear_pairing_prompt();
                }
                Task::none()
            }
            Message::AllowPairing => {
                if let Some(req) = self.pending_pair.take() {
                    self.config.paired_device = req.device_id;
                    self.config.paired_device_ip = Some(req.addr.ip());
                    self.session.set_paired_device(req.device_id, req.addr.ip());
                    self.session.clear_pairing_prompt();
                    // 保存失败时 persist_config 已写入错误提示，不能覆盖掉。
                    if self.persist_config() {
                        self.notice = i18n::tf(
                            "notice.pair_allowed",
                            &[
                                ("ip", &req.addr.ip()),
                                ("id", &format!("{:016x}", req.device_id)),
                            ],
                        );
                        self.notice_level = NoticeLevel::Info;
                    }
                    logf!(
                        "[P2P] 用户已允许设备 {:016x}（{}）",
                        req.device_id,
                        req.addr.ip()
                    );
                }
                Task::none()
            }
            Message::DenyPairing => {
                if let Some(req) = self.pending_pair.take() {
                    self.session.deny_pairing(req.device_id);
                    self.session.clear_pairing_prompt();
                    self.notice = i18n::tf(
                        "notice.pair_denied",
                        &[
                            ("ip", &req.addr.ip()),
                            ("id", &format!("{:016x}", req.device_id)),
                        ],
                    );
                    self.notice_level = NoticeLevel::Info;
                    logf!(
                        "[P2P] 用户已拒绝设备 {:016x}（{}）",
                        req.device_id,
                        req.addr.ip()
                    );
                }
                Task::none()
            }
            Message::HideWindow => {
                ui::latest_window_task(|id| iced::window::set_mode(id, iced::window::Mode::Hidden))
            }
            Message::ShowWindow => ui::latest_window_task(|id| {
                // 解除最小化必须走 iced（winit）而不是裸 ShowWindow：后者绕过
                // winit 的可见性/最小化标志，可能再度造成状态失同步（"X 失效"）。
                // 顺序：先展开最小化，再确保可见，最后抢前台。
                Task::batch([
                    iced::window::minimize(id, false),
                    iced::window::set_mode(id, iced::window::Mode::Windowed),
                    iced::window::gain_focus(id),
                ])
            }),
            Message::Quit => iced::exit(),
        }
    }

    fn subscription(&self) -> Subscription<Message> {
        let close_events = iced::event::listen_with(|event, _status, _id| {
            if let iced::Event::Window(window_event) = event {
                if matches!(window_event, iced::window::Event::CloseRequested) {
                    Some(Message::HideWindow)
                } else {
                    None
                }
            } else {
                None
            }
        });

        let mut subs = vec![
            close_events,
            Subscription::run_with((), |_| tray::tray_event_stream()),
            // id 不能与托盘流相同：run_with 的去重身份只由 id 决定，
            // 两个 `()` 会被 iced 合并成一条流。
            Subscription::run_with("show-request", |_| tray::show_request_stream()),
            // 键用 usb_link：勾选状态变化时 iced 会重建这条流
            Subscription::run_with(self.usb_link, usb_watch_stream),
            // 驱动库状态的周期探测（外部增删也能反映到菜单文案）
            Subscription::run_with("driver-watch", driver_watch_stream),
        ];

        if self.is_running {
            let key = net::ReceiverKey {
                session: Arc::clone(&self.session),
                listen_ip: self.config.listen_ip.clone(),
                listen_port: self.config.listen_port,
            };
            subs.push(Subscription::run_with(key, net::receiver_stream));
        }

        Subscription::batch(subs)
    }
}
