// Windows 防火墙自动放行（静默，无 cmd 窗口）
//
// 安全要点：规则限定 program + 具体端口 + 仅本地子网（remoteip=localsubnet）；
// profile=any 覆盖专用/公用/域网络（新 Wi-Fi 默认是公用），但仍不向子网外开放。
// 历史实现为整机开放所有入站 UDP，远超功能所需。
//
// 命名要点：netsh 使用自己的命令行解析器，含空格的 name 需要额外引号，
// 极易被截断成另一条规则（进而每次启动都"删不掉旧的、再加一条新的"）。
// 因此规则名保持 ASCII 且不含空格。
//
// 检查要点：增删规则需要管理员权限。历史实现每次启动都无条件"先删后加"，
// 普通权限下两次 netsh 都会失败——第一次管理员启动建好的规则明明有效，
// 第二次普通启动却报"添加失败"。因此先把检查前置：规则已完全匹配就
// 完全不动防火墙。检查用防火墙 COM API（`INetFwPolicy2`）：毫秒级、
// 不受系统语言影响、不启动额外进程；曾试过 PowerShell
// `Get-NetFirewallRule`，仅进程启动就要数秒，不可接受。

use crate::i18n;
use crate::logf;
use std::os::windows::process::CommandExt;
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::RPC_E_CHANGED_MODE;
use windows::Win32::Globalization::{GetOEMCP, MULTI_BYTE_TO_WIDE_CHAR_FLAGS, MultiByteToWideChar};
use windows::Win32::NetworkManagement::WindowsFirewall::{
    INetFwPolicy2, INetFwRule, NET_FW_ACTION_ALLOW, NET_FW_PROFILE2_ALL, NET_FW_PROFILE2_DOMAIN,
    NET_FW_PROFILE2_PRIVATE, NET_FW_PROFILE2_PUBLIC, NET_FW_RULE_DIR_IN, NetFwPolicy2,
};
use windows::Win32::Storage::FileSystem::GetLongPathNameW;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
    CoUninitialize,
};
use windows::Win32::System::Ole::IEnumVARIANT;
use windows::Win32::System::Threading::CREATE_NO_WINDOW;
use windows::Win32::System::Variant::{VARIANT, VT_DISPATCH, VariantClear};
use windows::core::{Interface, PCWSTR};

const RULE_NAME: &str = "UDP2CAL-In-UDP";
/// 发现服务固定端口
const DISCOVERY_PORT: u16 = crate::protocol::DISCOVER_PORT;
/// UDP 的 IANA 协议号（COM 层存数字）
const PROTOCOL_UDP: i32 = 17;

/// 单次 netsh 子进程的执行上限：netsh 卡住时不能无限占用调用方（后台任务
/// 持有 `FIREWALL_LOCK` 时尤其致命，后续启动任务会全部排队超时）。
const NETSH_TIMEOUT: Duration = Duration::from_secs(6);
/// 轮询 `try_wait` 的间隔（同时也是超时的粒度）。
const NETSH_POLL_INTERVAL: Duration = Duration::from_millis(25);

/// 有界等待的错误：进程 I/O 失败，超过上限（已 kill + wait 回收），或超时/出错
/// 后终止子进程本身失败（此时不再调用 `reap`/`wait`，避免把调用线程无界阻塞在
/// 卡死子进程上）。
#[derive(Debug, PartialEq, Eq)]
enum BoundedWaitError {
    Io(String),
    Timeout(Duration),
    KillFailed { timeout: Duration, error: String },
}

/// `netsh` 执行失败：超时（含子进程有界等待失败）已本地化为可展示文案，
/// 直接作为基础错误；启动/输出读取等其它失败交由上层包装 `error.firewall_cmd`。
#[derive(Debug, PartialEq, Eq)]
enum NetshFailure {
    Timeout(String),
    Other(String),
}

impl std::fmt::Display for NetshFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            NetshFailure::Timeout(msg) | NetshFailure::Other(msg) => f.write_str(msg),
        }
    }
}

/// 等待子进程所需的最小接口：便于用 mock 子进程做确定性的超时测试。
trait BoundedChild {
    /// 子进程是否已退出（不回收输出、不阻塞）。
    fn exited(&mut self) -> std::io::Result<bool>;
    fn kill(&mut self) -> std::io::Result<()>;
    fn reap(&mut self) -> std::io::Result<()>;
}

impl BoundedChild for Child {
    fn exited(&mut self) -> std::io::Result<bool> {
        Ok(self.try_wait()?.is_some())
    }

    fn kill(&mut self) -> std::io::Result<()> {
        Child::kill(self)
    }

    fn reap(&mut self) -> std::io::Result<()> {
        self.wait().map(|_| ())
    }
}

/// 轮询等待子进程到退出或超时；超时/出错时先 kill 再 wait 回收，避免留下
/// 僵尸/孤儿进程，并返回可区分的超时错误。若 kill 本身失败，则直接返回
/// `KillFailed` 而不调用 `reap`：进程可能仍存活，无界 `wait` 会把调用方再次
/// 卡死，有界等待的意义就丧失了。
fn wait_bounded<C: BoundedChild>(
    child: &mut C,
    timeout: Duration,
    poll_interval: Duration,
) -> Result<(), BoundedWaitError> {
    let deadline = Instant::now() + timeout;
    loop {
        match child.exited() {
            Ok(true) => return Ok(()),
            Ok(false) => {
                let now = Instant::now();
                if now >= deadline {
                    if let Err(e) = child.kill() {
                        return Err(BoundedWaitError::KillFailed {
                            timeout,
                            error: e.to_string(),
                        });
                    }
                    let _ = child.reap();
                    return Err(BoundedWaitError::Timeout(timeout));
                }
                // 最后一轮只睡剩余时间，避免超时后又多等一个完整轮询周期
                std::thread::sleep(poll_interval.min(deadline.saturating_duration_since(now)));
            }
            Err(e) => {
                if let Err(kill_err) = child.kill() {
                    return Err(BoundedWaitError::KillFailed {
                        timeout,
                        error: kill_err.to_string(),
                    });
                }
                let _ = child.reap();
                return Err(BoundedWaitError::Io(e.to_string()));
            }
        }
    }
}

fn netsh_timeout_error(timeout: Duration) -> String {
    let secs = timeout.as_secs().to_string();
    i18n::tf("error.firewall_timeout", &[("secs", &secs)])
}

/// 执行一次 netsh，带固定超时上限。超时终止子进程并返回明确错误。
///
/// 不能用 `Command::output()`：它没有超时，netsh 挂起时会永久占住
/// `FIREWALL_LOCK`，让之后的启动任务全部阻塞超时。注意有界等待只覆盖
/// `netsh` 子进程；COM 检查/枚举（`inspect_rules`）是同步调用，无法安全取消，
/// MpsSvc/FirewallAPI 挂起时后台线程可能滞留并继续持锁。
fn netsh(args: &[String]) -> Result<Output, NetshFailure> {
    let mut child = Command::new("netsh")
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW.0)
        .spawn()
        .map_err(|e| NetshFailure::Other(e.to_string()))?;
    match wait_bounded(&mut child, NETSH_TIMEOUT, NETSH_POLL_INTERVAL) {
        Ok(()) => child
            .wait_with_output()
            .map_err(|e| NetshFailure::Other(e.to_string())),
        Err(BoundedWaitError::Timeout(timeout)) => {
            Err(NetshFailure::Timeout(netsh_timeout_error(timeout)))
        }
        Err(BoundedWaitError::KillFailed { timeout, error }) => Err(NetshFailure::Timeout(
            format!("{} ({error})", netsh_timeout_error(timeout)),
        )),
        Err(BoundedWaitError::Io(e)) => Err(NetshFailure::Other(e)),
    }
}

/// COM 采集到的一条同名规则的全部关键属性（匹配与失败回滚共用）。
///
/// 把属性读取与判定分离：COM 层只负责取字段，`rule_matches` 是纯谓词，
/// 可逐属性翻转做表驱动测试。
#[derive(Debug, Clone, PartialEq, Eq)]
struct RuleAttrs {
    enabled: bool,
    action_allow: bool,
    dir_in: bool,
    protocol: i32,
    profiles: i32,
    application: String,
    service: String,
    local_ports: String,
    remote_ports: String,
    local_addresses: String,
    remote_addresses: String,
    interface_types: String,
    edge_traversal: bool,
}

/// 一次规则检查的结果：是否已完全匹配，以及所有同名旧规则的属性快照。
///
/// 快照用于“先删后加”失败时恢复旧规则，避免 add 失败后入站被永久阻断。
struct RuleInspection {
    matched: bool,
    existing: Vec<RuleAttrs>,
}

impl RuleInspection {
    fn empty() -> Self {
        Self {
            matched: false,
            existing: Vec::new(),
        }
    }
}

/// 检查现有规则是否已完全覆盖本次需求：
/// 同名规则存在，且 程序路径 / 两个端口 / UDP / 入站方向 / 允许动作 / 已启用 全部一致。
/// 返回 false 表示"未确认匹配"（不存在、不匹配或检查失败），调用方走增删路径。
#[cfg(test)]
fn matching_rule_exists(exe: &str, audio_port: u16) -> bool {
    inspect_rules(exe, audio_port).matched
}

/// `CoInitializeEx` 成功的配对守卫：`S_OK` 与 `S_FALSE` 都增加了本线程的 COM
/// 引用计数，必须且只需一次 `CoUninitialize`；`RPC_E_CHANGED_MODE` 或失败时
/// 不创建该守卫。
struct ComInitGuard;

impl Drop for ComInitGuard {
    fn drop(&mut self) {
        // SAFETY: 仅在本线程 `CoInitializeEx` 返回成功（S_OK/S_FALSE）后创建，
        // 与那次初始化一一配对；调用前 COM 对象均已释放。
        unsafe { CoUninitialize() };
    }
}

/// 检查并采集同名旧规则属性。COM 初始化失败时返回空快照（无法回滚，但保留
/// 原有“仍尝试增删”的行为并在日志中留下证据）。
fn inspect_rules(exe: &str, audio_port: u16) -> RuleInspection {
    // 生产中该函数运行在 `spawn_offline` 新建的后台线程上，不能假设主线程的
    // COM 初始化状态，必须在本线程自行成对初始化/反初始化。`RPC_E_CHANGED_MODE`
    // 表示本线程已被其它代码以不同套间模型初始化：COM 仍可用，但引用计数未增加，
    // 不得 `CoUninitialize`。真正的失败会走返回空快照的回退路径。
    let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    if hr.is_err() && hr != RPC_E_CHANGED_MODE {
        logf!("[Firewall] COM 初始化失败（{hr}），回退为先删后加");
        return RuleInspection::empty();
    }
    let com_guard = hr.is_ok().then_some(ComInitGuard);

    // 先拿到纯数据结果，确保 `try_inspect_rules` 内的 COM 对象全部释放后再
    // drop 守卫调用 `CoUninitialize`。
    let inspection = try_inspect_rules(exe, audio_port);
    drop(com_guard);

    match inspection {
        Some(inspection) if inspection.matched => {
            logf!("[Firewall] 现有规则已匹配（程序+端口），跳过 netsh");
            inspection
        }
        Some(inspection) => inspection,
        // 防火墙服务不可用、规则属性读取失败等：与"不存在"同等对待。
        // 普通权限下随后的增删会失败并提示，行为与历史实现一致。
        None => {
            logf!("[Firewall] 规则检查不可用或未命中，回退为先删后加");
            RuleInspection::empty()
        }
    }
}

/// 实际的 COM 检查。COM 对象创建/枚举失败返回 None（视为未确认匹配）。
///
/// 枚举全部规则而非 `Item(name)` 直取：netsh 容忍同名重复规则，`Item` 只返回
/// 其中一个——若同名存在一条 block 规则（block 优先于 allow），直取可能返回
/// allow 规则而误判"匹配"，入站实际仍被拦。因此要求"恰好一条同名规则且完全
/// 匹配"；同名重复一律回退增删路径（`netsh delete` 会清掉全部同名规则，同时
/// 由调用方在添加失败时用采集到的属性快照恢复）。
fn try_inspect_rules(exe: &str, audio_port: u16) -> Option<RuleInspection> {
    unsafe {
        let policy: INetFwPolicy2 =
            CoCreateInstance(&NetFwPolicy2, None, CLSCTX_INPROC_SERVER).ok()?;
        let rules = policy.Rules().ok()?;
        let ev: IEnumVARIANT = rules._NewEnum().ok()?.cast().ok()?;

        let mut same_name = 0usize;
        let mut matched = false;
        let mut complete = false;
        let mut existing = Vec::new();
        loop {
            let mut var = [VARIANT::default()];
            let mut fetched = 0u32;
            if ev.Next(&mut var, &mut fetched).is_err() {
                break;
            }
            if fetched == 0 {
                complete = true;
                break;
            }
            let rule: Option<INetFwRule> = if var[0].Anonymous.Anonymous.vt == VT_DISPATCH {
                (*var[0].Anonymous.Anonymous.Anonymous.pdispVal)
                    .as_ref()
                    .and_then(|disp| disp.cast::<INetFwRule>().ok())
            } else {
                None
            };
            let _ = VariantClear(&mut var[0]);
            let Some(rule) = rule else {
                // 未能识别枚举项时无法排除它也是同名规则；不得把部分扫描当成完整命中。
                complete = false;
                break;
            };
            let Ok(name) = rule.Name() else {
                // 名称读取失败时也无法证明剩余同名规则唯一。
                complete = false;
                break;
            };
            // 防火墙规则名按大小写不敏感匹配（netsh 用任意大小写都能查到同一条），
            // 同名判定必须同样不敏感，否则大小写变体的重复规则会绕过防重复保护
            if !name.display().to_string().eq_ignore_ascii_case(RULE_NAME) {
                continue;
            }
            same_name += 1;
            if let Some(attrs) = read_rule_attrs(&rule) {
                matched |= rule_matches(&attrs, exe, audio_port);
                existing.push(attrs);
            }
        }
        let confirmed = rule_confirmed(same_name, matched, complete).unwrap_or(false);
        Some(RuleInspection {
            matched: confirmed,
            existing,
        })
    }
}

/// 从 COM 规则对象采集属性；任一字段读取失败返回 None（不把它当作匹配）。
fn read_rule_attrs(rule: &INetFwRule) -> Option<RuleAttrs> {
    unsafe {
        Some(RuleAttrs {
            enabled: rule.Enabled().ok()?.as_bool(),
            action_allow: rule.Action().ok()? == NET_FW_ACTION_ALLOW,
            dir_in: rule.Direction().ok()? == NET_FW_RULE_DIR_IN,
            protocol: rule.Protocol().ok()?,
            profiles: rule.Profiles().ok()?,
            application: rule.ApplicationName().ok()?.display().to_string(),
            service: rule.ServiceName().ok()?.display().to_string(),
            local_ports: rule.LocalPorts().ok()?.display().to_string(),
            remote_ports: rule.RemotePorts().ok()?.display().to_string(),
            local_addresses: rule.LocalAddresses().ok()?.display().to_string(),
            remote_addresses: rule.RemoteAddresses().ok()?.display().to_string(),
            interface_types: rule.InterfaceTypes().ok()?.display().to_string(),
            edge_traversal: rule.EdgeTraversal().ok()?.as_bool(),
        })
    }
}

/// "确认命中"的判定：恰好一条同名规则、它完全匹配、且枚举完整跑完。
/// 单独提成纯函数并配表测试：这条判定保护的是"同名重复/枚举中断不得误判
/// 匹配"，回归（如改成 `>=1` 或删掉 complete 检查）会让 block 规则永远
/// 得不到自愈，所以 CI 必须能抓住它。
fn rule_confirmed(same_name: usize, matched: bool, complete: bool) -> Option<bool> {
    if !complete {
        // 枚举中断：无法确认没有更多同名规则，不能断言"匹配"。
        return None;
    }
    Some(same_name == 1 && matched)
}

/// 单条规则是否完全覆盖本次需求（纯谓词，属性来自 [`RuleAttrs`]）。
/// 审查结论：除程序/端口/协议/方向/动作/启用外，还必须核对 Profiles 与
/// 地址范围——历史版本曾用 `profile=private`、无 `remoteip` 写过同名规则，
/// 升级后若只看前者会把不适用的旧规则误判为匹配（公用网络下静默无声音）。
fn rule_matches(attrs: &RuleAttrs, exe: &str, audio_port: u16) -> bool {
    attrs.enabled
        && attrs.action_allow
        && attrs.dir_in
        && attrs.protocol == PROTOCOL_UDP
        // profile=any → 所有配置文件（实机规则为 2147483647）
        && attrs.profiles == NET_FW_PROFILE2_ALL.0
        // 程序路径：Windows 路径大小写不敏感
        && program_matches(&attrs.application, exe)
        // 端口集合：要求两个端口都精确存在且无多余（范围/乱序都算不匹配）
        && ports_match(&attrs.local_ports, [DISCOVERY_PORT, audio_port])
        // 远程端口必须不限：remoteport=5000 之类的同名规则只放行特定源端口，
        // 会拦掉手机实际源端口
        && remote_ports_any(&attrs.remote_ports)
        // 不能绑定 `service=`：绑定服务的同名规则不适用于本程序
        && attrs.service.trim().is_empty()
        // remoteip=localsubnet（COM 存 "LocalSubnet"）
        && attrs.remote_addresses.eq_ignore_ascii_case("LocalSubnet")
        // 未限定本地地址 → COM 存 "*"
        && attrs.local_addresses.eq_ignore_ascii_case("*")
        // 不限定接口类型（COM 存 "All"）且未启用边缘遍历
        && attrs.interface_types.eq_ignore_ascii_case("all")
        && !attrs.edge_traversal
}

/// 远程端口是否为“不限”：COM 存 `*`；netsh 语法/旧版本可能回 `any` 或空串。
fn remote_ports_any(stored: &str) -> bool {
    let s = stored.trim();
    s.is_empty() || s == "*" || s.eq_ignore_ascii_case("any")
}

/// 把程序路径规范化为可比较形式：先经 `GetLongPathNameW` 展开 8.3 短路径与
/// 大小写变体（路径不存在时回退原路径），再按 Unicode 小写比较（覆盖 NTFS
/// 不区分大小写）。写入规则（`desired_rule_attrs`）与匹配都用此口径。
fn normalize_program_path(path: &str) -> String {
    long_path_name(path)
        .unwrap_or_else(|| path.to_string())
        .to_lowercase()
}

/// 查询路径的长名称形式；空串、路径不存在或 API 失败返回 None。
fn long_path_name(path: &str) -> Option<String> {
    if path.is_empty() {
        return None;
    }
    let wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: `wide` 是以 NUL 结尾的合法 UTF-16 缓冲，长度由切片保证。
    unsafe {
        let needed = GetLongPathNameW(PCWSTR(wide.as_ptr()), None);
        if needed == 0 {
            return None;
        }
        let mut buf = vec![0u16; needed as usize];
        let written = GetLongPathNameW(PCWSTR(wide.as_ptr()), Some(&mut buf));
        if written == 0 {
            return None;
        }
        buf.truncate(written as usize);
        Some(String::from_utf16_lossy(&buf))
    }
}

fn program_matches(stored: &str, exe: &str) -> bool {
    normalize_program_path(stored) == normalize_program_path(exe)
}

fn ports_match(stored: &str, want: [u16; 2]) -> bool {
    let Ok(mut got) = stored
        .split(',')
        .map(|s| s.trim().parse::<u16>())
        .collect::<Result<Vec<_>, _>>()
    else {
        return false;
    };
    got.sort_unstable();
    let mut want = want.to_vec();
    want.sort_unstable();
    got == want
}

/// 按指定代码页把非 UTF-8 字节解码成宽字符文本；代码页不可用或调用失败时
/// 回退 `from_utf8_lossy`（不 panic、不丢全部信息）。
fn decode_with_codepage(bytes: &[u8], codepage: u32) -> String {
    if bytes.is_empty() {
        return String::new();
    }
    // SAFETY: 传入的字节切片长度由 Rust 保证；第一次调用查询所需宽字符数，
    // 第二次写入按查询长度分配的缓冲。
    unsafe {
        let needed = MultiByteToWideChar(codepage, MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0), bytes, None);
        if needed <= 0 {
            return String::from_utf8_lossy(bytes).into_owned();
        }
        let mut buf = vec![0u16; needed as usize];
        let written = MultiByteToWideChar(
            codepage,
            MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0),
            bytes,
            Some(&mut buf),
        );
        if written <= 0 {
            return String::from_utf8_lossy(bytes).into_owned();
        }
        buf.truncate(written as usize);
        String::from_utf16_lossy(&buf)
    }
}

/// 解码 netsh 输出：合法 UTF-8 原样返回（部分现代系统/配置为 UTF-8），否则按
/// 本机 OEM 代码页解码（netsh 控制台默认按 OEM 代码页输出，中文系统为 CP936 等）。
fn decode_netsh_bytes(bytes: &[u8]) -> String {
    match std::str::from_utf8(bytes) {
        Ok(text) => text.to_string(),
        // SAFETY: `GetOEMCP` 无参数、无失败模式。
        Err(_) => decode_with_codepage(bytes, unsafe { GetOEMCP() }),
    }
}

/// 格式化 netsh 失败细节：优先非空 stderr，其次非空 stdout（netsh 的错误
/// 文本常写在 stdout 而 stderr 为空），两者都空时回退退出码。两路输出按
/// UTF-8/OEM 代码页解码，避免中文系统乱码或解码失败丢原因。
fn netsh_failure_detail_from(stderr: &[u8], stdout: &[u8], code: Option<i32>) -> String {
    for raw in [stderr, stdout] {
        let text = decode_netsh_bytes(raw);
        let trimmed = text.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    match code {
        Some(code) => i18n::tf("error.netsh_exit_code", &[("code", &code)]),
        None => i18n::t("error.netsh_exit_unknown"),
    }
}

fn netsh_failure_detail(output: &std::process::Output) -> String {
    netsh_failure_detail_from(&output.stderr, &output.stdout, output.status.code())
}

/// 协议号 → netsh `protocol=` 值。
fn protocol_arg(protocol: i32) -> String {
    match protocol {
        6 => "tcp".into(),
        17 => "udp".into(),
        1 => "icmpv4".into(),
        58 => "icmpv6".into(),
        256 => "any".into(),
        other => other.to_string(),
    }
}

/// 配置文件位掩码 → netsh `profile=` 值（any / domain,private,public）。
fn profiles_arg(profiles: i32) -> String {
    if profiles == NET_FW_PROFILE2_ALL.0 {
        return "any".into();
    }
    let mut parts = Vec::new();
    if profiles & NET_FW_PROFILE2_DOMAIN.0 != 0 {
        parts.push("domain");
    }
    if profiles & NET_FW_PROFILE2_PRIVATE.0 != 0 {
        parts.push("private");
    }
    if profiles & NET_FW_PROFILE2_PUBLIC.0 != 0 {
        parts.push("public");
    }
    if parts.is_empty() {
        "any".into()
    } else {
        parts.join(",")
    }
}

/// 规则接口类型 → netsh `interfacetype=` 值。COM 的 `InterfaceTypes` 通常为
/// `"All"`（或空），单值 `LAN`/`Wireless`/`RAS` 可无损映射；多值/未知值在
/// netsh 语法中没有等价单值，回退 `any` 并留下日志说明（仅回滚恢复旧规则时
/// 可能遇到）。
fn interface_type_arg(interface_types: &str) -> &'static str {
    let trimmed = interface_types.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("all") {
        "any"
    } else if trimmed.eq_ignore_ascii_case("lan") {
        "lan"
    } else if trimmed.eq_ignore_ascii_case("wireless") {
        "wireless"
    } else if trimmed.eq_ignore_ascii_case("ras") {
        "ras"
    } else {
        logf!("[Firewall] 接口类型 `{interface_types}` 无法直接映射，回退 interfacetype=any");
        "any"
    }
}

/// 本程序期望的规则属性（匹配检查与新建命令共用同一口径）。
fn desired_rule_attrs(exe: &str, audio_port: u16) -> RuleAttrs {
    RuleAttrs {
        enabled: true,
        action_allow: true,
        dir_in: true,
        protocol: PROTOCOL_UDP,
        profiles: NET_FW_PROFILE2_ALL.0,
        // 写入规则时使用解析后的长路径，避免 8.3 短路径 exe 造成后续匹配/展示漂移
        application: normalize_program_path(exe),
        service: String::new(),
        local_ports: format!("{DISCOVERY_PORT},{audio_port}"),
        remote_ports: "*".into(),
        local_addresses: "*".into(),
        remote_addresses: "LocalSubnet".into(),
        interface_types: "All".into(),
        edge_traversal: false,
    }
}

/// 由规则属性构造 `netsh advfirewall firewall add rule ...` 参数。
///
/// 同时用于新建规则与失败回滚：回滚把 COM 采集到的旧属性原样写回，尽量恢复
/// 程序/端口/协议/方向/动作/配置文件/地址范围/启用状态/接口类型/边缘遍历。
/// `*` 地址与端口在 netsh 语法里对应 `any`/省略。
///
/// 参数值内不得再嵌入双引号：`Command::args` 会按 Windows 命令行（MSVC）
/// 规则自动为含空格的参数加引号，内嵌引号会被转义成字面 `\"` 导致 netsh
/// 报 `A specified value is not valid.`；`program=C:\My App\app.exe` 直接
/// 作为一个参数传入即可。
fn build_add_rule_args(rule_name: &str, attrs: &RuleAttrs) -> Vec<String> {
    let mut args: Vec<String> = vec![
        "advfirewall".into(),
        "firewall".into(),
        "add".into(),
        "rule".into(),
        format!("name={rule_name}"),
        format!("dir={}", if attrs.dir_in { "in" } else { "out" }),
        format!(
            "action={}",
            if attrs.action_allow { "allow" } else { "block" }
        ),
        format!("protocol={}", protocol_arg(attrs.protocol)),
    ];
    if !attrs.local_ports.is_empty() && attrs.local_ports != "*" {
        args.push(format!("localport={}", attrs.local_ports));
    }
    if !attrs.remote_ports.is_empty() && attrs.remote_ports != "*" {
        args.push(format!("remoteport={}", attrs.remote_ports));
    }
    if !attrs.application.is_empty() {
        args.push(format!("program={}", attrs.application));
    }
    if !attrs.service.is_empty() {
        args.push(format!("service={}", attrs.service));
    }
    args.push(format!(
        "enable={}",
        if attrs.enabled { "yes" } else { "no" }
    ));
    args.push(format!("profile={}", profiles_arg(attrs.profiles)));
    args.push(format!(
        "interfacetype={}",
        interface_type_arg(&attrs.interface_types)
    ));
    args.push(format!(
        "edge={}",
        if attrs.edge_traversal { "yes" } else { "no" }
    ));
    if !attrs.remote_addresses.is_empty() && attrs.remote_addresses != "*" {
        args.push(format!(
            "remoteip={}",
            if attrs.remote_addresses.eq_ignore_ascii_case("any") {
                "any"
            } else {
                &attrs.remote_addresses
            }
        ));
    }
    if !attrs.local_addresses.is_empty() && attrs.local_addresses != "*" {
        args.push(format!(
            "localip={}",
            if attrs.local_addresses.eq_ignore_ascii_case("any") {
                "any"
            } else {
                &attrs.local_addresses
            }
        ));
    }
    args
}

/// 用属性快照恢复同名旧规则；全部成功才返回 Ok。
fn restore_rules(rules: &[RuleAttrs], rule_name: &str) -> Result<(), String> {
    let mut errors = Vec::new();
    for attrs in rules {
        let args = build_add_rule_args(rule_name, attrs);
        match netsh(&args) {
            Ok(out) if out.status.success() => {}
            Ok(out) => errors.push(netsh_failure_detail(&out)),
            Err(e) => errors.push(e.to_string()),
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("; "))
    }
}

/// 添加失败后的旧规则回滚。仅在 delete 成功时恢复：delete 失败说明旧规则
/// 大概率仍完整保留，重复添加同名规则只会制造副本。返回恢复失败原因。
fn restore_after_failed_add(
    old_rules: &[RuleAttrs],
    delete_failed: Option<&str>,
) -> Option<String> {
    if delete_failed.is_some() {
        logf!("[Firewall] 删除旧规则失败，旧规则可能仍在，跳过回滚以避免重复规则");
        return None;
    }
    if old_rules.is_empty() {
        return None;
    }
    match restore_rules(old_rules, RULE_NAME) {
        Ok(()) => {
            logf!(
                "[Firewall] 添加规则失败，已恢复 {} 条旧规则参数",
                old_rules.len()
            );
            None
        }
        Err(e) => {
            logf!("[Firewall] 添加规则失败且恢复旧规则也失败: {e}");
            Some(e)
        }
    }
}

/// 添加命令成功后的验收。
///
/// `netsh add` 退出码为 0 不代表最终状态正确：若 delete 失败（旧同名规则
/// 可能仍在，包括 block 规则）或曾存在旧快照，必须用 `inspect` 复核“恰好
/// 一条完全匹配规则”。只有本就不存在旧规则且 delete 成功时才无需复核。
/// delete 失败仅因规则不存在、且复核通过时返回 Ok。
fn verify_added_rule(
    old_rules: &[RuleAttrs],
    delete_failed: Option<&str>,
    inspect: impl FnOnce() -> RuleInspection,
) -> Result<(), String> {
    if delete_failed.is_none() && old_rules.is_empty() {
        return Ok(());
    }
    if inspect().matched {
        return Ok(());
    }
    let mut parts = Vec::new();
    if let Some(del) = delete_failed {
        parts.push(i18n::tf("error.firewall_delete_detail", &[("err", &del)]));
    }
    parts.push(i18n::t("error.firewall_verify_detail"));
    Err(parts.join("; "))
}

/// 添加/更新放行规则。
/// `audio_port` 为实际监听端口；`program` 为当前可执行文件路径。
pub fn add_firewall_rule(audio_port: u16) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| i18n::tf("error.exe_path", &[("err", &e)]))?;
    let exe_str = exe.to_string_lossy();

    // 规则已完全匹配时不动防火墙：普通权限下 netsh 增删必然失败，
    // 但第一次管理员启动留下的规则仍然有效，报错只会误导用户。
    // 检查同时采集同名旧规则属性，供添加失败时回滚。
    let inspection = inspect_rules(&exe_str, audio_port);
    if inspection.matched {
        return Ok(());
    }
    let old_rules = inspection.existing;

    // 先删除旧规则（可能本来就不存在）；失败要记录原因，供错误回报与回滚决策。
    let delete_result = netsh(&[
        "advfirewall".into(),
        "firewall".into(),
        "delete".into(),
        "rule".into(),
        format!("name={RULE_NAME}"),
    ]);
    let delete_failed = match delete_result {
        Ok(out) if out.status.success() => None,
        Ok(out) => Some(netsh_failure_detail(&out)),
        Err(e) => Some(e.to_string()),
    };
    if let Some(err) = &delete_failed {
        logf!("[Firewall] 删除旧规则失败（继续尝试添加）: {err}");
    }

    let desired = desired_rule_attrs(&exe_str, audio_port);
    let add_args = build_add_rule_args(RULE_NAME, &desired);
    match netsh(&add_args) {
        Ok(out) if out.status.success() => {
            // add 退出码成功不等于最终规则正确：delete 失败（旧同名规则可能
            // 仍在，甚至是 block）或有旧快照时，必须复核恰好一条完全匹配。
            match verify_added_rule(&old_rules, delete_failed.as_deref(), || {
                inspect_rules(&exe_str, audio_port)
            }) {
                Ok(()) => Ok(()),
                Err(detail) => {
                    logf!("[Firewall] 规则添加命令成功但复核失败: {detail}");
                    Err(i18n::tf(
                        "error.firewall_rule_detail",
                        &[("detail", &detail)],
                    ))
                }
            }
        }
        Ok(out) => {
            let add_err = netsh_failure_detail(&out);
            let rollback_err = restore_after_failed_add(&old_rules, delete_failed.as_deref());
            let mut parts = vec![add_err];
            if let Some(del) = &delete_failed {
                parts.push(i18n::tf("error.firewall_delete_detail", &[("err", del)]));
            }
            if let Some(restore) = &rollback_err {
                parts.push(i18n::tf(
                    "error.firewall_restore_detail",
                    &[("err", restore)],
                ));
            }
            let detail = parts.join("; ");
            logf!("[Firewall] 添加规则失败: {detail}");
            Err(i18n::tf(
                "error.firewall_rule_detail",
                &[("detail", &detail)],
            ))
        }
        Err(e) => {
            let base = match &e {
                // 超时文本已本地化且自带“超时/终止”语义，不再套“命令执行失败”
                NetshFailure::Timeout(msg) => msg.clone(),
                NetshFailure::Other(msg) => i18n::tf("error.firewall_cmd", &[("err", msg)]),
            };
            let rollback_err = restore_after_failed_add(&old_rules, delete_failed.as_deref());
            logf!("[Firewall] 执行添加规则命令失败: {e}");
            if let Some(del) = &delete_failed {
                logf!("[Firewall] 旧规则删除错误: {del}");
            }
            Err(match rollback_err {
                Some(restore) => {
                    let restore = i18n::tf("error.firewall_restore_detail", &[("err", &restore)]);
                    format!("{base}; {restore}")
                }
                None => base,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 端口集合比较：正序/乱序命中；多余端口、范围写法、非数字、空串不命中。
    #[test]
    fn ports_match_exact_set() {
        assert!(ports_match("44043,44044", [44043, 44044]));
        assert!(ports_match("44044,44043", [44043, 44044]));
        assert!(ports_match(" 44043 , 44044 ", [44043, 44044]));
        assert!(!ports_match("44043", [44043, 44044]));
        assert!(!ports_match("44043,44044,44045", [44043, 44044]));
        assert!(!ports_match("44043-44044", [44043, 44044]));
        assert!(!ports_match("", [44043, 44044]));
        assert!(!ports_match("x,y", [44043, 44044]));
    }

    /// 程序路径比较：仅大小写差异命中；路径不同不命中。
    #[test]
    fn program_matches_case_insensitive() {
        assert!(program_matches(
            r"C:\Users\21248\Documents\GitHub\UDP2CAL\udp2cal.exe",
            r"c:\users\21248\documents\github\udp2cal\UDP2CAL.exe"
        ));
        assert!(!program_matches(
            r"C:\Program Files\UDP2CAL\udp2cal.exe",
            r"C:\Users\21248\Documents\GitHub\UDP2CAL\udp2cal.exe"
        ));
    }

    /// "确认命中"判定：恰好一条同名规则且完全匹配且枚举完整。
    /// 重复规则（2 条）与枚举中断（complete=false）都不得误判命中。
    #[test]
    fn rule_confirmed_requires_unique_match_and_complete_enum() {
        assert_eq!(rule_confirmed(1, true, true), Some(true));
        assert_eq!(rule_confirmed(2, true, true), Some(false)); // 同名重复
        assert_eq!(rule_confirmed(0, true, true), Some(false)); // 规则不存在
        assert_eq!(rule_confirmed(1, false, true), Some(false)); // 属性不符
        assert_eq!(rule_confirmed(1, true, false), None); // 枚举中断
        assert_eq!(rule_confirmed(2, true, false), None);
    }

    fn matching_attrs() -> RuleAttrs {
        RuleAttrs {
            enabled: true,
            action_allow: true,
            dir_in: true,
            protocol: PROTOCOL_UDP,
            profiles: NET_FW_PROFILE2_ALL.0,
            application: r"C:\Applications\UDP2CAL\udp2cal.exe".into(),
            service: String::new(),
            local_ports: "44043,44044".into(),
            remote_ports: "*".into(),
            local_addresses: "*".into(),
            remote_addresses: "LocalSubnet".into(),
            interface_types: "All".into(),
            edge_traversal: false,
        }
    }

    /// 属性谓词逐项翻转：任一项偏离需求都必须判定不匹配。
    #[test]
    fn rule_matches_rejects_each_attribute_flip() {
        let exe = r"c:\applications\udp2cal\UDP2CAL.exe";
        let base = matching_attrs();
        assert!(rule_matches(&base, exe, 44044));

        let flipped = vec![
            RuleAttrs {
                enabled: false,
                ..base.clone()
            },
            RuleAttrs {
                action_allow: false,
                ..base.clone()
            },
            RuleAttrs {
                dir_in: false,
                ..base.clone()
            },
            RuleAttrs {
                protocol: 6, // TCP
                ..base.clone()
            },
            RuleAttrs {
                profiles: NET_FW_PROFILE2_PRIVATE.0,
                ..base.clone()
            },
            RuleAttrs {
                application: r"C:\Other\other.exe".into(),
                ..base.clone()
            },
            RuleAttrs {
                local_ports: "44043".into(),
                ..base.clone()
            },
            RuleAttrs {
                local_ports: "44043,44044,44045".into(),
                ..base.clone()
            },
            RuleAttrs {
                local_ports: "44043-44044".into(),
                ..base.clone()
            },
            // 带 remoteport 限制的同名规则只放行特定手机源端口，必须视为不匹配
            RuleAttrs {
                remote_ports: "5000".into(),
                ..base.clone()
            },
            RuleAttrs {
                remote_ports: "5000,6000".into(),
                ..base.clone()
            },
            RuleAttrs {
                remote_ports: "5000-6000".into(),
                ..base.clone()
            },
            // 绑定 service= 的同名规则不适用于本程序
            RuleAttrs {
                service: "MyService".into(),
                ..base.clone()
            },
            RuleAttrs {
                remote_addresses: "192.168.1.0/24".into(),
                ..base.clone()
            },
            RuleAttrs {
                local_addresses: "192.168.1.10".into(),
                ..base.clone()
            },
            RuleAttrs {
                local_addresses: "LocalSubnet".into(),
                ..base.clone()
            },
            // 限定接口类型（如仅 LAN）的规则不覆盖无线/其它接口
            RuleAttrs {
                interface_types: "LAN".into(),
                ..base.clone()
            },
            RuleAttrs {
                interface_types: String::new(),
                ..base.clone()
            },
            // 启用边缘遍历的规则允许来自本地子网之外的流量
            RuleAttrs {
                edge_traversal: true,
                ..base.clone()
            },
        ];
        for (idx, attrs) in flipped.iter().enumerate() {
            assert!(
                !rule_matches(attrs, exe, 44044),
                "第 {idx} 项属性翻转后仍被误判为匹配: {attrs:?}"
            );
        }
        // 端口顺序、程序大小写、地址大小写不敏感；remote_ports 的空/any 与 "*" 同义
        let normalized = RuleAttrs {
            application: base.application.to_uppercase(),
            local_ports: "44044,44043".into(),
            remote_ports: " ANY ".into(),
            remote_addresses: "localsubnet".into(),
            interface_types: "all".into(),
            ..base.clone()
        };
        assert!(rule_matches(&normalized, exe, 44044));
        let empty_remote = RuleAttrs {
            remote_ports: String::new(),
            ..base.clone()
        };
        assert!(rule_matches(&empty_remote, exe, 44044));
        assert!(remote_ports_any("*"));
        assert!(remote_ports_any("any"));
        assert!(remote_ports_any(""));
        assert!(!remote_ports_any("5000"));
    }

    /// 添加成功后：旧规则残留/删除失败时只有复核命中才报成功；否则 Err
    /// 必须带删除原因与复核失败细节。
    #[test]
    fn add_success_requires_verification_when_delete_failed_or_old_rules_exist() {
        let attrs = matching_attrs();
        let matched = || RuleInspection {
            matched: true,
            existing: vec![attrs.clone()],
        };
        let unmatched = || RuleInspection {
            matched: false,
            existing: vec![attrs.clone()],
        };

        // 无旧快照且 delete 成功：无需复核（不触碰 COM），直接成功
        let inspected = std::cell::Cell::new(false);
        let res = verify_added_rule(&[], None, || {
            inspected.set(true);
            unmatched()
        });
        assert_eq!(res, Ok(()));
        assert!(!inspected.get(), "无旧规则时不应额外复核");

        // delete 失败但只是旧规则本不存在、复核确认唯一匹配：允许成功
        assert_eq!(verify_added_rule(&[], Some("not found"), matched), Ok(()));
        // 曾存在旧快照：同样必须复核
        assert_eq!(
            verify_added_rule(std::slice::from_ref(&attrs), None, matched),
            Ok(())
        );

        // delete 失败且复核未命中：Err 必须同时携带删除与复核错误（均为当前语言文案）
        let err = verify_added_rule(&[], Some("access denied"), unmatched).unwrap_err();
        let delete_detail = i18n::tf("error.firewall_delete_detail", &[("err", &"access denied")]);
        assert!(err.contains(&delete_detail), "{err}");
        let verify_detail = i18n::t("error.firewall_verify_detail");
        assert!(err.contains(&verify_detail), "{err}");
        assert!(!err.contains("delete:"), "不得出现硬编码英文前缀: {err}");
        assert!(!err.contains("verify:"), "不得出现硬编码英文前缀: {err}");
        // 旧快照存在、delete 成功但复核未命中（旧规则可能仍在）：Err
        let err = verify_added_rule(std::slice::from_ref(&attrs), None, unmatched).unwrap_err();
        assert!(err.contains(&verify_detail), "{err}");
        assert!(!err.contains("delete:"), "无删除错误时不应伪造: {err}");
        assert!(!err.contains("verify:"), "不得出现硬编码英文前缀: {err}");
    }

    /// 回滚/新建命令必须保留关键属性，且 profile/protocol/* 地址映射正确。
    #[test]
    fn netsh_add_args_preserve_rule_attributes() {
        let attrs = matching_attrs();
        let args = build_add_rule_args(RULE_NAME, &attrs);
        let joined = args.join(" ");
        for expected in [
            "add",
            "rule",
            &format!("name={RULE_NAME}"),
            "dir=in",
            "action=allow",
            "protocol=udp",
            "localport=44043,44044",
            r"program=C:\Applications\UDP2CAL\udp2cal.exe",
            "enable=yes",
            "profile=any",
            "interfacetype=any",
            "edge=no",
            "remoteip=LocalSubnet",
        ] {
            assert!(
                args.iter().any(|a| a == expected),
                "命令缺少参数 {expected}: {joined}"
            );
        }
        assert!(
            !args.iter().any(|a| a.starts_with("remoteport=")),
            "* 远程端口应省略"
        );
        assert!(
            !args.iter().any(|a| a.starts_with("localip=")),
            "* 本地地址应省略"
        );
        // 参数值中不得出现内嵌双引号（Command::args 会自动为含空格参数加引号，
        // 内嵌引号会被转义成字面 `\"` 导致 netsh 报值无效）
        assert!(
            args.iter().all(|a| !a.contains('"')),
            "参数值不得包含裸双引号: {joined}"
        );

        let desired_exe = r"C:\Applications\UDP2CAL\udp2cal.exe";
        let desired = desired_rule_attrs(desired_exe, 44044);
        let desired_program = format!("program={}", normalize_program_path(desired_exe));
        let desired_args = build_add_rule_args(RULE_NAME, &desired);
        for expected in [
            desired_program.as_str(),
            "interfacetype=any",
            "edge=no",
            "profile=any",
            "remoteip=LocalSubnet",
        ] {
            assert!(
                desired_args.iter().any(|a| a == expected),
                "新建命令缺少参数 {expected}: {}",
                desired_args.join(" ")
            );
        }
        assert!(
            desired_args.iter().all(|a| !a.contains('"')),
            "新建参数值不得包含裸双引号: {}",
            desired_args.join(" ")
        );

        let custom = RuleAttrs {
            enabled: false,
            action_allow: false,
            dir_in: false,
            protocol: 6,
            profiles: NET_FW_PROFILE2_PRIVATE.0 | NET_FW_PROFILE2_PUBLIC.0,
            application: r"C:\My App\app.exe".into(),
            service: "MyService".into(),
            local_ports: "44043,44044".into(),
            remote_ports: "5000,6000".into(),
            local_addresses: "192.168.1.0/24".into(),
            remote_addresses: "192.168.1.0/24".into(),
            interface_types: "Wireless".into(),
            edge_traversal: true,
        };
        let args = build_add_rule_args(RULE_NAME, &custom);
        for expected in [
            "dir=out",
            "action=block",
            "protocol=tcp",
            "remoteport=5000,6000",
            r"program=C:\My App\app.exe",
            "service=MyService",
            "enable=no",
            "profile=private,public",
            "interfacetype=wireless",
            "edge=yes",
            "remoteip=192.168.1.0/24",
            "localip=192.168.1.0/24",
        ] {
            assert!(
                args.iter().any(|a| a == expected),
                "恢复命令缺少参数 {expected}: {}",
                args.join(" ")
            );
        }
        assert!(
            args.iter().all(|a| !a.contains('"')),
            "恢复参数值不得包含裸双引号: {}",
            args.join(" ")
        );

        assert_eq!(interface_type_arg("All"), "any");
        assert_eq!(interface_type_arg(""), "any");
        assert_eq!(interface_type_arg("LAN"), "lan");
        assert_eq!(interface_type_arg("wireless"), "wireless");
        assert_eq!(interface_type_arg("RAS"), "ras");
        assert_eq!(interface_type_arg("LAN,Wireless"), "any");
        assert_eq!(interface_type_arg("Unknown"), "any");

        assert_eq!(protocol_arg(17), "udp");
        assert_eq!(protocol_arg(6), "tcp");
        assert_eq!(protocol_arg(1), "icmpv4");
        assert_eq!(protocol_arg(58), "icmpv6");
        assert_eq!(protocol_arg(256), "any");
        assert_eq!(protocol_arg(99), "99");
        assert_eq!(profiles_arg(NET_FW_PROFILE2_ALL.0), "any");
        assert_eq!(profiles_arg(NET_FW_PROFILE2_DOMAIN.0), "domain");
        assert_eq!(
            profiles_arg(NET_FW_PROFILE2_DOMAIN.0 | NET_FW_PROFILE2_PUBLIC.0),
            "domain,public"
        );
        assert_eq!(profiles_arg(0), "any");
    }

    /// mock 子进程：模拟"第 N 次轮询后退出"或永不退出，并记录是否被终止/回收；
    /// 可注入 kill/exited 失败以覆盖有界失败分支。
    struct MockChild {
        /// Some(n)：前 n 次轮询返回未退出，第 n+1 次退出；None：永不退出
        polls_before_exit: Option<usize>,
        exit_error: Option<String>,
        kill_error: Option<String>,
        killed: bool,
        reaped: bool,
    }

    impl MockChild {
        fn exiting_after(polls: usize) -> Self {
            Self {
                polls_before_exit: Some(polls),
                exit_error: None,
                kill_error: None,
                killed: false,
                reaped: false,
            }
        }

        fn hanging() -> Self {
            Self {
                polls_before_exit: None,
                exit_error: None,
                kill_error: None,
                killed: false,
                reaped: false,
            }
        }

        fn with_kill_error(mut self, error: &str) -> Self {
            self.kill_error = Some(error.to_string());
            self
        }

        fn with_exit_error(mut self, error: &str) -> Self {
            self.exit_error = Some(error.to_string());
            self
        }
    }

    impl BoundedChild for MockChild {
        fn exited(&mut self) -> std::io::Result<bool> {
            if let Some(error) = self.exit_error.take() {
                return Err(std::io::Error::other(error));
            }
            match self.polls_before_exit.as_mut() {
                None => Ok(false),
                Some(0) => Ok(true),
                Some(n) => {
                    *n -= 1;
                    Ok(false)
                }
            }
        }

        fn kill(&mut self) -> std::io::Result<()> {
            self.killed = true;
            match &self.kill_error {
                Some(error) => Err(std::io::Error::other(error.clone())),
                None => Ok(()),
            }
        }

        fn reap(&mut self) -> std::io::Result<()> {
            self.reaped = true;
            Ok(())
        }
    }

    /// 有界等待：正常退出不 kill；超时必须 kill + reap 并返回明确 Timeout。
    #[test]
    fn bounded_wait_kills_hanging_child_on_timeout() {
        let mut quick = MockChild::exiting_after(2);
        assert_eq!(
            wait_bounded(&mut quick, Duration::from_secs(1), Duration::from_millis(1)),
            Ok(())
        );
        assert!(!quick.killed && !quick.reaped, "正常退出不应终止子进程");

        let timeout = Duration::from_millis(20);
        let mut hanging = MockChild::hanging();
        let started = Instant::now();
        assert_eq!(
            wait_bounded(&mut hanging, timeout, Duration::from_millis(5)),
            Err(BoundedWaitError::Timeout(timeout))
        );
        assert!(hanging.killed, "超时必须终止卡住的子进程");
        assert!(hanging.reaped, "超时终止后必须 wait 回收");
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "有界等待不得长时间阻塞"
        );
    }

    /// kill 失败时不得再调用 `reap`（进程可能仍活着，无界 `wait` 会再次卡死
    /// 调用方），应立刻返回 KillFailed；超时与 exited() 出错两条路径一致。
    #[test]
    fn bounded_wait_kill_failure_skips_reap_and_returns_error() {
        let timeout = Duration::from_millis(20);
        let mut stuck = MockChild::hanging().with_kill_error("kill denied");
        let started = Instant::now();
        match wait_bounded(&mut stuck, timeout, Duration::from_millis(5)) {
            Err(BoundedWaitError::KillFailed { timeout: t, error }) => {
                assert_eq!(t, timeout);
                assert!(error.contains("kill denied"), "{error}");
            }
            other => panic!("超时且 kill 失败应返回 KillFailed，实际 {other:?}"),
        }
        assert!(stuck.killed, "应尝试终止卡住的子进程");
        assert!(!stuck.reaped, "kill 失败后不得调用 reap（可能无界 wait）");
        assert!(started.elapsed() < Duration::from_secs(2));

        // exited() 本身失败、随后 kill 也失败：同样立即返回且不 reap。
        let mut errored = MockChild::hanging()
            .with_exit_error("wait failed")
            .with_kill_error("kill denied");
        match wait_bounded(
            &mut errored,
            Duration::from_secs(5),
            Duration::from_millis(5),
        ) {
            Err(BoundedWaitError::KillFailed { error, .. }) => {
                assert!(error.contains("kill denied"), "{error}");
            }
            other => panic!("IO 出错且 kill 失败应返回 KillFailed，实际 {other:?}"),
        }
        assert!(errored.killed);
        assert!(!errored.reaped, "kill 失败后不得调用 reap");
    }

    /// netsh 失败细节：优先 stderr，其次 stdout（netsh 常把错误写 stdout），
    /// 两者都空时才回退退出码。
    #[test]
    fn netsh_failure_detail_prefers_stderr_then_stdout_then_exit_code() {
        assert_eq!(
            netsh_failure_detail_from(b"stderr detail\r\n", b"stdout detail", Some(1)),
            "stderr detail"
        );
        assert_eq!(
            netsh_failure_detail_from(b" \r\n", b"stdout detail\r\n", Some(1)),
            "stdout detail"
        );
        assert_eq!(
            netsh_failure_detail_from(b"", b"  \n", Some(5)),
            i18n::tf("error.netsh_exit_code", &[("code", &5)])
        );
        assert_eq!(
            netsh_failure_detail_from(b"", b"", None),
            i18n::t("error.netsh_exit_unknown")
        );
        // 非 UTF-8 字节走 OEM 解码，不得 panic 或丢成空串。
        let oem = netsh_failure_detail_from(b"", &[0xD6, 0xD0], Some(1));
        assert_eq!(oem, decode_netsh_bytes(&[0xD6, 0xD0]));
        assert!(!oem.is_empty());
    }

    fn codepage_available(codepage: u32) -> bool {
        // SAFETY: 仅用单字节 ASCII 探测代码页是否可用。
        unsafe { MultiByteToWideChar(codepage, MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0), b"a", None) > 0 }
    }

    /// 字节解码：合法 UTF-8 原样；否则按指定代码页（GBK CP936 的“中”为
    /// D6 D0）解码；非法字节保持替换字符、不 panic；代码页不可用时跳过该
    /// 断言并在测试中仍验证 UTF-8/非法字节路径。
    #[test]
    fn decode_with_codepage_decodes_oem_and_invalid_bytes() {
        // 合法 UTF-8 优先原样返回。
        assert_eq!(decode_netsh_bytes("中文错误".as_bytes()), "中文错误");
        assert_eq!(decode_with_codepage(&[], 936), "");
        // 非 UTF-8 字节走 OEM 解码，不做本机代码页假设。
        assert!(!decode_netsh_bytes(&[0xD6, 0xD0]).is_empty());
        // 0xFF 在 UTF-8 与 CP936 中都不是合法首字节，其后 ASCII 仍应保留。
        let lossy = decode_with_codepage(&[0xFF, b'.', b'A'], 65001);
        assert!(
            lossy.contains(".A"),
            "非法字节应 lossy 保留可解码部分: {lossy}"
        );
        if codepage_available(936) {
            assert_eq!(decode_with_codepage(&[0xD6, 0xD0], 936), "中");
            let bad = decode_with_codepage(&[0xFF, b'.', b'A'], 936);
            assert!(
                bad.contains(".A"),
                "非法字节不得导致 panic 或整串丢失: {bad}"
            );
        }
    }

    /// 程序路径规范化：不存在的路径回退原值并转小写；非 ASCII 大小写等价；
    /// 真实文件经 `GetLongPathNameW` 返回长路径，8.3 短名与其规范化结果一致
    ///（本机未启用 8.3 短名时跳过短名断言）。
    #[test]
    fn normalize_program_path_handles_long_paths_and_case() {
        assert_eq!(normalize_program_path(""), "");
        assert!(long_path_name("").is_none());
        assert_eq!(
            normalize_program_path(r"C:\UDP2CAL-NoSuchDir-9f3a\Sub\APP.EXE"),
            r"c:\udp2cal-nosuchdir-9f3a\sub\app.exe"
        );
        assert_eq!(
            normalize_program_path(r"C:\Ünïcode\ÄPP.EXE"),
            normalize_program_path(r"c:\ünïcode\äpp.exe")
        );
        assert!(program_matches(
            r"C:\Ünïcode\ÄPP.EXE",
            r"c:\ünïcode\äpp.exe"
        ));

        let unique = format!("udp2cal-fw-norm-{}", std::process::id());
        let dir = std::env::temp_dir().join(unique);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("LongFileNameForShortPathTest.exe");
        std::fs::write(&file, b"").unwrap();
        let path = file.to_string_lossy().into_owned();
        let long = long_path_name(&path).expect("存在的文件应能取得长路径");
        assert!(
            long.eq_ignore_ascii_case(&path),
            "长路径应与原始路径等价: {long} vs {path}"
        );
        let normalized = normalize_program_path(&path);
        assert_eq!(normalized, normalized.to_lowercase());
        assert!(normalized.ends_with("longfilenameforshortpathtest.exe"));
        // 大小写变体路径经 GetLongPathNameW 解析回同一长路径并小写后相等。
        assert_eq!(normalized, normalize_program_path(&path.to_uppercase()));

        let short = short_path_name(&path);
        if let Some(short) = short.filter(|short| !short.eq_ignore_ascii_case(&path)) {
            assert_eq!(
                normalize_program_path(&short),
                normalized,
                "8.3 短路径 {short} 应与长路径规范化结果一致"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn short_path_name(path: &str) -> Option<String> {
        use windows::Win32::Storage::FileSystem::GetShortPathNameW;
        let wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
        // SAFETY: `wide` 以 NUL 结尾；先查询长度再按所需长度分配缓冲。
        unsafe {
            let needed = GetShortPathNameW(PCWSTR(wide.as_ptr()), None);
            if needed == 0 {
                return None;
            }
            let mut buf = vec![0u16; needed as usize];
            let written = GetShortPathNameW(PCWSTR(wide.as_ptr()), Some(&mut buf));
            if written == 0 {
                return None;
            }
            buf.truncate(written as usize);
            Some(String::from_utf16_lossy(&buf))
        }
    }

    /// 机器相关测试：需要本机存在一条 `UDP2CAL-In-UDP` 规则。
    /// 通过环境变量指定该规则记录的程序路径，未设置时跳过（CI 无防火墙前提）。
    #[test]
    fn com_check_hits_stored_rule() {
        let Ok(exe) = std::env::var("UDP2CAL_TEST_RULE_EXE") else {
            return;
        };
        // 现有规则的端口为 发现端口+44044，程序路径一致 → 必须命中
        assert!(matching_rule_exists(&exe, 44044));
        // 程序路径不一致（如调试 exe）→ 不得命中，必须走增删路径
        assert!(!matching_rule_exists(
            r"C:\definitely-not-this-program.exe",
            44044
        ));
    }
}
