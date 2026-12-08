//! AOA（Android Open Accessory）主机端：枚举、握手、配件设备 Bulk 收发。
//!
//! 与 `scripts/aoatest/aoa_probe.py` 的语义一致：
//! 普通模式下发 `GET_PROTOCOL(51)` → `SEND_STRING(52)`×6 → `START(53)`，
//! 之后手机重枚举成 `18d1:2d0x`，主机重新打开并 **真实 claim** 接口。
//!
//! 踩过的坑（勿回退）：
//! - 必须真实 `claim_interface`：伪造"已 claim"会让 libusb 报
//!   `winusbx_submit_bulk_transfer: unable to match endpoint to an open interface`。
//! - 读到 `Pipe`（端点 halt）后必须 `clear_halt` 再退避重试，否则端点永久停摆。
//! - 手机端若没有 App 打开配件 FD，OUT 端点会一直 NAK（写超时），几秒后
//!   部分 ROM（vivo）会把设备踢回 MTP —— 这不是主机侧错误。

use rusb::{ConfigDescriptor, Context, DeviceHandle, TransferType, UsbContext};
use std::time::{Duration, Instant};

/// Google 的 AOA 配件模式固定 VID/PID，与手机品牌无关：驱动只需覆盖这几个 ID。
pub const AOA_VID: u16 = 0x18D1;
pub const AOA_PIDS: [u16; 6] = [0x2D00, 0x2D01, 0x2D02, 0x2D03, 0x2D04, 0x2D05];

/// 常见安卓厂商 VID（普通模式）。AOA 只能由主机发起，所以必须先在普通模式下
/// 打开设备才能发 51/52/53。
const ANDROID_VIDS: &[u16] = &[
    0x18D1, 0x2D95, 0x04E8, 0x22B8, 0x2717, 0x12D1, 0x0BB4, 0x05C6, 0x1004, 0x2A70, 0x2916, 0x0FCE,
];

const REQ_GET_PROTOCOL: u8 = 51;
const REQ_SEND_STRING: u8 = 52;
const REQ_START: u8 = 53;
const CTRL_IN: u8 = 0xC0;
const CTRL_OUT: u8 = 0x40;

/// 配件标识：`STRINGS[0]`/`STRINGS[1]`（manufacturer/model）必须与安卓端
/// `res/xml/accessory_filter.xml` 逐字符一致，否则手机不会拉起 App。
pub const STRINGS: [&str; 6] = [
    "UDP2CAL",
    "UDP2CAL-AOA-Test",
    "UDP2CAL AOA link",
    "1.0",
    "https://udp2cal.local/",
    "0001",
];

pub const CTRL_TIMEOUT: Duration = Duration::from_millis(1000);
/// START 之后等设备重枚举的时间。手机侧没装匹配 App 时不会响应配件意图，
/// 但设备本身仍会重枚举，因此这里只等枚举、不等 App。
const REENUM_WAIT: Duration = Duration::from_secs(6);

/// 一条 USB 链路的可用性状态（直接映射到托盘/日志文案）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkState {
    /// 用户未启用 USB 链路
    Disabled,
    /// 正在枚举/握手
    Probing,
    /// 配件模式就绪，可做 Bulk 收发
    Linked { pid: u16, ep_in: u8, ep_out: u8 },
    /// 没找到安卓设备
    NoDevice,
    /// 找到设备但打不开：Windows 缺 WinUSB 绑定（下一步由 libwdi 安装）
    NoDriver,
    Failed(String),
}

/// 内部错误分类，用于把 rusb 的错误映射成对用户有意义的结论。
enum OpenError {
    NoDevice,
    NoDriver(String),
    Failed(String),
}

/// 已打开的配件链路。持有 libusb 句柄，Drop 时自动 release/close。
pub struct AoaLink {
    handle: DeviceHandle<Context>,
    pub pid: u16,
    pub ep_in: u8,
    pub ep_out: u8,
}

impl AoaLink {
    /// Bulk OUT 写。`Pipe`（端点 halt）会先 `clear_halt` 再返回错误，供调用方退避重试。
    pub fn write(&self, buf: &[u8], timeout: Duration) -> Result<usize, String> {
        match self.handle.write_bulk(self.ep_out, buf, timeout) {
            Ok(n) => Ok(n),
            Err(rusb::Error::Pipe) => {
                let _ = self.handle.clear_halt(self.ep_out);
                let _ = self.handle.clear_halt(self.ep_in);
                Err("端点 halt 已清除（手机端可能尚未接管）".into())
            }
            Err(e) => Err(format!("bulk 写失败: {e}")),
        }
    }

    /// Bulk IN 读。
    pub fn read(&self, buf: &mut [u8], timeout: Duration) -> Result<usize, String> {
        match self.handle.read_bulk(self.ep_in, buf, timeout) {
            Ok(n) => Ok(n),
            Err(rusb::Error::Pipe) => {
                let _ = self.handle.clear_halt(self.ep_in);
                Err("端点 halt 已清除".into())
            }
            Err(e) => Err(format!("bulk 读失败: {e}")),
        }
    }

    pub fn describe(&self) -> String {
        format!(
            "18d1:{:04x} bulk IN=0x{:02x} OUT=0x{:02x}",
            self.pid, self.ep_in, self.ep_out
        )
    }
}

/// 在配置描述符里找一对 Bulk IN/OUT（AOA 固定 interface 0，但仍按描述符扫描，
/// 兼容个别 ROM 把配件接口换个编号）。返回 `(interface, ep_in, ep_out)`。
fn pick_endpoints(cfg: &ConfigDescriptor) -> Option<(u8, u8, u8)> {
    for itf in cfg.interfaces() {
        for desc in itf.descriptors() {
            let mut ep_in = None;
            let mut ep_out = None;
            for ep in desc.endpoint_descriptors() {
                if ep.transfer_type() != TransferType::Bulk {
                    continue;
                }
                if ep.address() & 0x80 != 0 {
                    ep_in = Some(ep.address());
                } else {
                    ep_out = Some(ep.address());
                }
            }
            if let (Some(ei), Some(eo)) = (ep_in, ep_out) {
                return Some((desc.interface_number(), ei, eo));
            }
        }
    }
    None
}

/// 打开配件模式设备（若存在）。设备已配置时 `set_active_configuration` 返回
/// Busy，忽略即可——真正常见的失败是"没有 WinUSB 绑定"，映射到 `NoDriver`。
fn open_accessory(ctx: &Context) -> Result<AoaLink, OpenError> {
    let devices = ctx
        .devices()
        .map_err(|e| OpenError::Failed(format!("枚举 USB 失败: {e}")))?;
    for dev in devices.iter() {
        let Ok(desc) = dev.device_descriptor() else {
            continue;
        };
        if desc.vendor_id() != AOA_VID || !AOA_PIDS.contains(&desc.product_id()) {
            continue;
        }
        let pid = desc.product_id();
        let handle = match dev.open() {
            Ok(h) => h,
            Err(e @ (rusb::Error::NotSupported | rusb::Error::Access)) => {
                return Err(OpenError::NoDriver(format!("配件设备打开失败: {e}")));
            }
            Err(e) => return Err(OpenError::Failed(format!("打开配件设备失败: {e}"))),
        };
        let _ = handle.set_active_configuration(1);
        let cfg = dev
            .active_config_descriptor()
            .or_else(|_| dev.config_descriptor(0))
            .map_err(|e| OpenError::Failed(format!("读取配置描述符失败: {e}")))?;
        let Some((iface, ep_in, ep_out)) = pick_endpoints(&cfg) else {
            return Err(OpenError::Failed("配件设备没有 Bulk IN/OUT 端点对".into()));
        };
        // 真实 claim：不能跳过，否则后续 bulk 传输会 "unable to match endpoint"
        handle
            .claim_interface(iface)
            .map_err(|e| OpenError::Failed(format!("claim 接口 {iface} 失败: {e}")))?;
        return Ok(AoaLink {
            handle,
            pid,
            ep_in,
            ep_out,
        });
    }
    Err(OpenError::NoDevice)
}

/// 找一台"普通模式"的安卓设备并打开，供握手使用。
fn open_normal_mode(ctx: &Context) -> Result<DeviceHandle<Context>, OpenError> {
    let devices = ctx
        .devices()
        .map_err(|e| OpenError::Failed(format!("枚举 USB 失败: {e}")))?;
    let mut saw_any = false;
    let mut last_err = None;
    for dev in devices.iter() {
        let Ok(desc) = dev.device_descriptor() else {
            continue;
        };
        if !ANDROID_VIDS.contains(&desc.vendor_id()) || AOA_PIDS.contains(&desc.product_id()) {
            continue;
        }
        saw_any = true;
        match dev.open() {
            Ok(handle) => return Ok(handle),
            Err(e) => last_err = Some(e),
        }
    }
    if !saw_any {
        return Err(OpenError::NoDevice);
    }
    Err(match last_err {
        // 普通模式接口被 MTP/ADB 驱动占用：libusb 打不开，必须先装 WinUSB
        Some(e @ (rusb::Error::NotSupported | rusb::Error::Access)) => {
            OpenError::NoDriver(format!("普通模式接口被系统驱动占用: {e}"))
        }
        Some(e) => OpenError::Failed(format!("打开安卓设备失败: {e}")),
        None => OpenError::NoDevice,
    })
}

/// 51 → 52×6 → 53。成功后设备会重枚举，调用方必须先 drop 这个 handle。
fn handshake(handle: &DeviceHandle<Context>) -> Result<u16, OpenError> {
    let mut buf = [0u8; 2];
    let n = handle
        .read_control(CTRL_IN, REQ_GET_PROTOCOL, 0, 0, &mut buf, CTRL_TIMEOUT)
        .map_err(|e| OpenError::Failed(format!("GET_PROTOCOL 失败: {e}")))?;
    if n == 0 {
        return Err(OpenError::Failed("GET_PROTOCOL 返回空".into()));
    }
    let proto = u16::from_le_bytes([buf[0], if n > 1 { buf[1] } else { 0 }]);
    if proto == 0 {
        return Err(OpenError::Failed("设备不支持 AOA（协议版本 0）".into()));
    }
    for (index, text) in STRINGS.iter().enumerate() {
        let mut data = text.as_bytes().to_vec();
        data.push(0);
        handle
            .write_control(
                CTRL_OUT,
                REQ_SEND_STRING,
                0,
                index as u16,
                &data,
                CTRL_TIMEOUT,
            )
            .map_err(|e| OpenError::Failed(format!("SEND_STRING[{index}] 失败: {e}")))?;
    }
    handle
        .write_control(CTRL_OUT, REQ_START, 0, 0, &[], CTRL_TIMEOUT)
        .map_err(|e| OpenError::Failed(format!("START 失败: {e}")))?;
    Ok(proto)
}

/// 是否是已知安卓厂商 VID（普通模式）或 AOA 配件 VID。
/// 驱动安装（libwdi）用它决定"这台设备该不该绑 WinUSB"。
pub fn is_android_vid(vid: u16) -> bool {
    ANDROID_VIDS.contains(&vid)
}

fn already_linked(link: &AoaLink) -> LinkState {
    LinkState::Linked {
        pid: link.pid,
        ep_in: link.ep_in,
        ep_out: link.ep_out,
    }
}

/// 建立链路：已在配件模式则直接接管；否则在普通模式下握手并等重枚举。
///
/// 阻塞调用（内部有 sleep），必须放在后台线程执行。
pub fn bring_up() -> LinkState {
    let ctx = match Context::new() {
        Ok(ctx) => ctx,
        Err(e) => return LinkState::Failed(format!("libusb 初始化失败: {e}")),
    };

    // 1) 已经是配件模式（上次已切换，手机还没退回）：直接接管
    match open_accessory(&ctx) {
        Ok(link) => return already_linked(&link),
        Err(OpenError::NoDevice) => {}
        Err(OpenError::NoDriver(e)) => {
            eprintln!("[USB] {e}");
            return LinkState::NoDriver;
        }
        Err(OpenError::Failed(e)) => return LinkState::Failed(e),
    }

    // 2) 普通模式：握手切到配件模式
    let handle = match open_normal_mode(&ctx) {
        Ok(handle) => handle,
        Err(OpenError::NoDevice) => return LinkState::NoDevice,
        Err(OpenError::NoDriver(e)) => {
            eprintln!("[USB] {e}");
            return LinkState::NoDriver;
        }
        Err(OpenError::Failed(e)) => return LinkState::Failed(e),
    };
    let proto = match handshake(&handle) {
        Ok(proto) => proto,
        Err(OpenError::NoDriver(e)) => return LinkState::Failed(format!("握手异常: {e}")),
        Err(OpenError::NoDevice) => return LinkState::Failed("握手异常: 设备已消失".into()),
        Err(OpenError::Failed(e)) => return LinkState::Failed(e),
    };
    eprintln!("[USB] GET_PROTOCOL = {proto}，已发送 START，等待重枚举");
    // 重枚举前必须释放句柄，否则设备节点变化后句柄失效
    drop(handle);

    let deadline = Instant::now() + REENUM_WAIT;
    while Instant::now() < deadline {
        match open_accessory(&ctx) {
            Ok(link) => {
                eprintln!("[USB] 配件模式就绪: {}", link.describe());
                return already_linked(&link);
            }
            Err(OpenError::Failed(e)) => return LinkState::Failed(e),
            Err(OpenError::NoDriver(_)) | Err(OpenError::NoDevice) => {
                std::thread::sleep(Duration::from_millis(150));
            }
        }
    }
    LinkState::Failed(format!(
        "START 已发送，但 {}s 内未出现配件设备（检查手机端是否装有匹配 accessory_filter 的 App）",
        REENUM_WAIT.as_secs()
    ))
}

/// 只枚举、不打开：判断配件设备当前是否还挂在总线上。
///
/// 拔线后手机立刻退回 MTP，`18d1:2d0x` 从设备列表消失——这就是"链路已死"的
/// 最可靠信号。相比在隧道线程里靠读超时猜，枚举一次只要几十微秒。
pub fn accessory_present() -> bool {
    let Ok(ctx) = Context::new() else {
        return false;
    };
    let Ok(devices) = ctx.devices() else {
        return false;
    };
    for dev in devices.iter() {
        let Ok(desc) = dev.device_descriptor() else {
            continue;
        };
        if desc.vendor_id() == AOA_VID && AOA_PIDS.contains(&desc.product_id()) {
            return true;
        }
    }
    false
}

/// 已就绪时重新打开一条链路（数据通道用；失败返回带原因的字符串）。
pub fn open_linked() -> Result<AoaLink, String> {
    let ctx = Context::new().map_err(|e| format!("libusb 初始化失败: {e}"))?;
    match open_accessory(&ctx) {
        Ok(link) => Ok(link),
        Err(OpenError::NoDriver(e)) => Err(format!("缺少 WinUSB 驱动绑定: {e}")),
        Err(OpenError::NoDevice) => Err("未发现配件模式设备（18d1:2d0x）".into()),
        Err(OpenError::Failed(e)) => Err(e),
    }
}
