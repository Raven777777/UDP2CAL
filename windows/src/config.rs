// 配置管理 - 注册表读写
use crate::i18n;
use crate::logf;
use crate::protocol::rtp::{WATER_TARGET_MAX_MS, WATER_TARGET_MIN_MS};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use winreg::enums::{RegType, *};
use winreg::{RegKey, RegValue};

const REG_PATH: &str = "Software\\UDP2CAL";
const RUN_VALUE: &str = "UDP2CAL";
const DEVICE_ID_VALUE: &str = "device_id";
const RUN_KEY_PATH: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
const DEVICE_ID_FILE: &str = "device_id";
/// 保存配置时涉及的全部值名；失败回滚按同一列表恢复旧值。
const SAVE_FIELDS: [&str; 7] = [
    "listen_ip",
    "listen_port",
    "auto_start",
    DEVICE_ID_VALUE,
    "reverse_enabled",
    "water_target_ms",
    "language",
];

#[derive(Debug, Clone)]
pub struct Config {
    pub listen_ip: String,
    pub listen_port: u32,
    pub auto_start: u32,
    pub device_id: u64,
    pub reverse_enabled: u32,
    /// 正向接收目标水位（ms）；0 = 未显式设置，回退环境变量/默认值
    pub water_target_ms: u32,
    /// 界面语言代码；空串 = 跟随系统
    pub language: String,
}

/// 进程级设备 ID 缓存。
/// 生成动作必须**只发生一次**：历史上 `get_device_id()` 每次遇到 device_id==0
/// 都会生成新的随机值，导致每次 save() 都在改写设备身份。
static DEVICE_ID: OnceLock<u64> = OnceLock::new();

/// 默认监听端口：直接派生自协议常量，修改协议端口时无需再手改此处。
const DEFAULT_LISTEN_PORT: u32 = crate::protocol::DEFAULT_LISTEN_PORT as u32;

/// 端口合法区间。注册表里的 DWORD 是外部输入（可手改、可被旧版本写入）：
/// 超出 1..=65535 的值必须在加载时归一，因为下游有多处 `as u16` 截断
/// （DISCOVER_REPLY 广播、防火墙规则），截断后的回绕端口与实际 bind 用值
/// 不一致：广播出去的是错端口、防火墙放行的是错端口，而 bind 反而失败。
/// 发现端口（44043）由常驻发现服务占用，监听它必定 bind 失败，同样归一。
fn sanitize_port(v: u32) -> u32 {
    if (1..=65535).contains(&v) && v != u32::from(crate::protocol::DISCOVER_PORT) {
        v
    } else {
        DEFAULT_LISTEN_PORT
    }
}

/// 注册表的 water_target_ms 同样是外部输入：0 表示未设置，其余钳到允许区间。
fn sanitize_water_target(v: u32) -> u32 {
    if v == 0 {
        0
    } else {
        v.clamp(WATER_TARGET_MIN_MS, WATER_TARGET_MAX_MS)
    }
}

/// 合法监听地址的字面量默认值（所有网卡）。
const DEFAULT_LISTEN_IP: &str = "0.0.0.0";
/// 主机名形式监听地址的最大长度：注册表是外部输入，超长垃圾串不得原样进 UI/绑定。
const MAX_LISTEN_HOST_LEN: usize = 40;

/// 校验并规范化监听地址：合法 IPv4/IPv6 字面量、`localhost`（忽略大小写）
/// 或 ≤ 40 字符、每段仅 `[A-Za-z0-9-]` 且不以 `-` 开头/结尾的多段主机名；
/// 不合法（含空串）返回 `None`。`app.rs` 启动校验与 [`sanitize_listen_ip`]
/// 共用本函数，避免加载与启动口径不一致。
///
/// 返回 trim 后的输入原样（IP 字面量与主机名均保留用户输入的大小写）。
/// IP 字面量必须先于长度限制判定：合法 IPv6 文本最长 45 字符（如带内嵌
/// IPv4 的全长地址），先按 40 字符截断会把合法地址误判为垃圾并回退默认值。
pub(crate) fn normalize_listen_ip(raw: &str) -> Option<String> {
    let ip = raw.trim();
    if ip.is_empty() {
        return None;
    }
    if ip.parse::<std::net::IpAddr>().is_ok() {
        return Some(ip.to_string());
    }
    if ip.len() > MAX_LISTEN_HOST_LEN {
        return None;
    }
    let is_localhost = ip.eq_ignore_ascii_case("localhost");
    let labels_ok = ip.split('.').all(|label| {
        !label.is_empty()
            && label.len() <= 63
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    });
    // 单标签任意主机名（如 18 个 W）会被界面地址栏截断成过宽文本；
    // 主机名仅接受多段 FQDN 形式（localhost 例外）。
    if is_localhost || (labels_ok && ip.contains('.')) {
        Some(ip.to_string())
    } else {
        None
    }
}

/// 收紧注册表 `listen_ip`：不合法或空值归一为默认 `0.0.0.0`。
fn sanitize_listen_ip(raw: &str) -> String {
    normalize_listen_ip(raw).unwrap_or_else(|| DEFAULT_LISTEN_IP.to_string())
}

impl Default for Config {
    fn default() -> Self {
        Self {
            listen_ip: DEFAULT_LISTEN_IP.into(),
            listen_port: DEFAULT_LISTEN_PORT,
            auto_start: 0,
            device_id: 0,
            reverse_enabled: 0,
            water_target_ms: 0,
            language: String::new(),
        }
    }
}

/// 注册表 `device_id` 的读取结果：必须区分“键不存在”与“读取/类型异常”。
///
/// 历史实现用 `get_qword` 在类型非 REG_QWORD 或读取失败时静默回退 0，随后
/// 每次都生成新 ID——Android 侧保存的 `expectedDeviceId` 校验随之永久失败。
#[derive(Debug, Clone, PartialEq, Eq)]
enum DeviceIdValue {
    /// 键或值不存在 / 显式写 0：首次使用，可生成。
    Missing,
    /// 读到合法非零 ID。
    Valid(u64),
    /// 读取失败或类型/内容无法解释：记录原因并可回退文件。
    Invalid(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DeviceIdSource {
    Registry,
    File,
    Generated,
}

/// 解析注册表 REG_SZ 设备 ID：`0x` 前缀十六进制、含 `a-f`（不区分大小写）
/// 的十六进制串，其余按十进制。
///
/// 16 位纯数字仍按十进制：历史上按十进制保存的 REG_SZ（如 `1234567890123456`）
/// 不得因升级而改成 hex 解释导致设备 ID 静默漂移。Android 保存的 16 位 hex
/// 通常含 `a-f`，或带 `0x` 前缀，仍按十六进制解析。回退文件固定按严格 16 位
/// hex 读取（见 [`parse_device_id_file_str`]），与本函数语义分开。
fn parse_device_id_str(raw: &str) -> Option<u64> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        return u64::from_str_radix(hex, 16).ok();
    }
    // 含十六进制字母 a-f/A-F 的串按 hex；其余（含 16 位纯数字）按十进制
    if s.bytes().any(|b| matches!(b, b'a'..=b'f' | b'A'..=b'F')) {
        return u64::from_str_radix(s, 16).ok();
    }
    s.parse::<u64>().ok()
}

/// 回退文件固定写成 16 位无前缀十六进制（见 [`write_device_id_file`]）。
///
/// 文件读取必须严格按该格式解析，不能复用通用解析：曾经全数字的 16 位
/// 十六进制（如 `0000000000001234`）被优先当作十进制，读成 1234 后设备
/// ID 漂移，注册表可写时还会把错误 ID 写回。允许可选的 `0x` 前缀。
fn parse_device_id_file_str(raw: &str) -> Option<u64> {
    let s = raw.trim();
    let hex = s
        .strip_prefix("0x")
        .or_else(|| s.strip_prefix("0X"))
        .unwrap_or(s);
    if hex.len() != 16 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    u64::from_str_radix(hex, 16).ok()
}

/// 按注册表值类型解析设备 ID。零值视为“未设置”。
fn parse_device_id_raw(vtype: RegType, bytes: &[u8]) -> DeviceIdValue {
    let value = match vtype {
        REG_QWORD if bytes.len() == 8 => {
            u64::from_ne_bytes(bytes.try_into().expect("len already checked"))
        }
        REG_DWORD if bytes.len() == 4 => {
            u32::from_ne_bytes(bytes.try_into().expect("len already checked")) as u64
        }
        REG_DWORD_BIG_ENDIAN if bytes.len() == 4 => {
            u32::from_be_bytes(bytes.try_into().expect("len already checked")) as u64
        }
        REG_BINARY if bytes.len() == 8 => {
            u64::from_ne_bytes(bytes.try_into().expect("len already checked"))
        }
        REG_SZ | REG_EXPAND_SZ => {
            if !bytes.len().is_multiple_of(2) {
                return DeviceIdValue::Invalid(format!(
                    "REG_SZ 设备 ID 字节长度非法（{}）",
                    bytes.len()
                ));
            }
            // UTF-16LE，可能带结尾 NUL
            let words: Vec<u16> = bytes
                .as_chunks::<2>()
                .0
                .iter()
                .map(|c| u16::from_le_bytes(*c))
                .take_while(|&w| w != 0)
                .collect();
            let text = String::from_utf16_lossy(&words);
            match parse_device_id_str(&text) {
                Some(v) => v,
                None => {
                    return DeviceIdValue::Invalid(format!(
                        "无法解析 REG_SZ 设备 ID（{}）",
                        text.trim()
                    ));
                }
            }
        }
        other => {
            return DeviceIdValue::Invalid(format!(
                "不支持的注册表类型 {other:?} 或长度 {}",
                bytes.len()
            ));
        }
    };
    if value == 0 {
        DeviceIdValue::Missing
    } else {
        DeviceIdValue::Valid(value)
    }
}

/// 读取注册表 `device_id` 原始值并分类。
fn read_device_id_registry(key: &RegKey) -> DeviceIdValue {
    match key.get_raw_value(DEVICE_ID_VALUE) {
        Ok(raw) => parse_device_id_raw(raw.vtype, &raw.bytes),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound || e.raw_os_error() == Some(2) => {
            DeviceIdValue::Missing
        }
        Err(e) => DeviceIdValue::Invalid(format!("读取失败: {e}")),
    }
}

fn device_id_file_path() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("UDP2CAL")
        .join(DEVICE_ID_FILE)
}

fn read_device_id_file_at(path: &Path) -> Option<u64> {
    let text = std::fs::read_to_string(path).ok()?;
    let id = parse_device_id_file_str(&text)?;
    (id != 0).then_some(id)
}

fn read_device_id_file() -> Option<u64> {
    read_device_id_file_at(&device_id_file_path())
}

fn write_device_id_file_at(path: &Path, id: u64) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    std::fs::write(path, format!("{id:016x}\n")).map_err(|e| e.to_string())
}

fn write_device_id_file(id: u64) -> Result<(), String> {
    write_device_id_file_at(&device_id_file_path(), id)
}

/// 注册表 ID 合法时补齐回退文件：仅当回退文件缺失或与注册表 ID 不同才写入。
/// 返回 `true` 表示确实写入了文件，`false` 表示已一致无需重写。
fn sync_device_id_file_if_needed(path: &Path, id: u64, file: Option<u64>) -> Result<bool, String> {
    if file == Some(id) {
        return Ok(false);
    }
    write_device_id_file_at(path, id)?;
    Ok(true)
}

fn persist_device_id_registry(id: u64) -> Result<(), String> {
    let (key, _) = RegKey::predef(HKEY_CURRENT_USER)
        .create_subkey(REG_PATH)
        .map_err(|e| e.to_string())?;
    key.set_value(DEVICE_ID_VALUE, &id)
        .map_err(|e| e.to_string())
}

/// 选出本次进程使用的设备 ID（纯函数，便于表测试）。
///
/// 优先级：注册表合法非零 → 回退文件合法非零 → 生成新的非零 ID。
/// 即使生成器返回 0 也继续生成，直到得到协议允许的非零值。
fn choose_device_id(
    reg: DeviceIdValue,
    file: Option<u64>,
    mut generate: impl FnMut() -> u64,
) -> (u64, DeviceIdSource) {
    if let DeviceIdValue::Valid(id) = reg
        && id != 0
    {
        return (id, DeviceIdSource::Registry);
    }
    if let Some(id) = file
        && id != 0
    {
        return (id, DeviceIdSource::File);
    }
    let mut id = generate();
    while id == 0 {
        id = generate();
    }
    (id, DeviceIdSource::Generated)
}

fn generate_device_id_value() -> u64 {
    u64::from_be_bytes(crate::protocol::generate_device_id())
}

/// 读取或首次生成并落盘设备 ID（线程安全、幂等）。
fn resolve_device_id(reg: DeviceIdValue) -> u64 {
    *DEVICE_ID.get_or_init(|| {
        if let DeviceIdValue::Invalid(reason) = &reg {
            logf!("[Config] device_id 读取/类型异常（{reason}），尝试文件回退或重新生成");
        }
        let file = read_device_id_file();
        let (id, source) = choose_device_id(reg, file, generate_device_id_value);
        match source {
            DeviceIdSource::Registry => {
                // 升级用户或旧版本可能没有回退文件：补齐它，注册表读数一旦异常
                // 仍可恢复原 ID。失败不影响本次返回的合法注册表 ID。
                if let Err(e) = sync_device_id_file_if_needed(&device_id_file_path(), id, file) {
                    logf!("[Config] 同步设备 ID 回退文件失败: {e}");
                }
                id
            }
            DeviceIdSource::File => {
                // 曾因注册表写入失败落到文件：本次尝试写回，成功后后续启动直接读注册表
                if let Err(e) = persist_device_id_registry(id) {
                    logf!("[Config] 从回退文件恢复设备 ID 后写回注册表失败: {e}");
                }
                id
            }
            DeviceIdSource::Generated => {
                if let Err(e) = persist_device_id_registry(id) {
                    logf!("[Config] 设备 ID 写入注册表失败: {e}");
                }
                if let Err(e) = write_device_id_file(id) {
                    logf!("[Config] 设备 ID 写入回退文件失败: {e}");
                }
                id
            }
        }
    })
}

/// 从配置键读取并规范化界面语言（未知/空白归一为空串 = 跟随系统）。
fn load_language_from(key: &RegKey) -> String {
    i18n::normalize_code(&get_string(key, "language", ""))
}

/// 只读取界面语言：单实例提示发生在完整配置加载之前，避免第二实例
/// 触发设备 ID 生成/写入。
pub fn load_language() -> String {
    RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey_with_flags(REG_PATH, KEY_READ)
        .map(|key| load_language_from(&key))
        .unwrap_or_default()
}

impl Config {
    pub fn set_reverse_enabled(&mut self, enable: bool) {
        self.reverse_enabled = if enable { 1 } else { 0 };
    }

    pub fn is_auto_start(&self) -> bool {
        self.auto_start != 0
    }

    pub fn get_device_id(&self) -> u64 {
        if self.device_id != 0 {
            self.device_id
        } else {
            resolve_device_id(DeviceIdValue::Missing)
        }
    }

    pub fn get_device_id_bytes(&self) -> [u8; 8] {
        self.get_device_id().to_be_bytes()
    }

    pub fn load() -> Self {
        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        let path = match hkcu.open_subkey_with_flags(REG_PATH, KEY_READ) {
            Ok(k) => k,
            Err(e) => {
                if e.kind() != std::io::ErrorKind::NotFound {
                    logf!("[Config] 打开注册表配置失败（{e}），使用默认配置");
                }
                // 无注册表项时仍需返回一个稳定的设备 ID
                return Self {
                    device_id: resolve_device_id(DeviceIdValue::Missing),
                    ..Self::default()
                };
            }
        };
        let stored_id = read_device_id_registry(&path);
        Self {
            listen_ip: sanitize_listen_ip(&get_string(&path, "listen_ip", DEFAULT_LISTEN_IP)),
            listen_port: sanitize_port(get_dword(&path, "listen_port", DEFAULT_LISTEN_PORT)),
            auto_start: get_dword(&path, "auto_start", 0),
            device_id: resolve_device_id(stored_id),
            reverse_enabled: get_dword(&path, "reverse_enabled", 0),
            water_target_ms: sanitize_water_target(get_dword(&path, "water_target_ms", 0)),
            language: load_language_from(&path),
        }
    }

    pub fn save(&self) -> Result<(), std::io::Error> {
        // 先解析稳定 ID：若尚无 ID，先走一次生成/持久化，不把它卷进事务字段快照。
        let device_id = self.get_device_id();
        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        let (key, _) = hkcu.create_subkey(REG_PATH)?;
        // 逐字段写入本身非原子；失败时按写入前快照回滚全部字段，避免注册表停在
        // “一半新一半旧”的状态（界面提示失败但部分设置已生效）。
        with_registry_rollback(&key, &SAVE_FIELDS, || {
            key.set_value("listen_ip", &self.listen_ip)?;
            key.set_value("listen_port", &self.listen_port)?;
            key.set_value("auto_start", &self.auto_start)?;
            // 注意：写回的是已缓存的稳定 ID，不会重新生成
            key.set_value(DEVICE_ID_VALUE, &device_id)?;
            key.set_value("reverse_enabled", &self.reverse_enabled)?;
            key.set_value("water_target_ms", &self.water_target_ms)?;
            key.set_value("language", &self.language)?;
            Ok(())
        })
    }

    /// 生效的接收目标水位：显式设置优先，否则沿用环境变量/编译默认值。
    pub fn resolved_water_target_ms(&self) -> u32 {
        if self.water_target_ms == 0 {
            crate::protocol::rtp::water_target_ms()
        } else {
            self.water_target_ms
        }
    }

    /// 写入/删除开机自启项（`HKCU\...\Run` 与配置键 `auto_start` 同事务）。
    /// 任一写入失败都会把已写项回滚到旧值；内存状态仅两者都成功后更新。
    /// 返回 Err 表示注册表写入失败（调用方必须据此回滚 UI 开关）。
    pub fn set_auto_start(&mut self, enable: bool) -> Result<(), String> {
        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        // 必须用 create_subkey：Run 键可能不存在（新用户配置/被精简系统移除），
        // 只 open 会让首次开启自启永远失败。
        let (run_key, _) = hkcu
            .create_subkey(RUN_KEY_PATH)
            .map_err(|e| i18n::tf("error.auto_start_open", &[("err", &e)]))?;
        // exe 路径必须在任何写入前取得，失败时注册表保持原状。
        let exe = if enable {
            Some(std::env::current_exe().map_err(|e| i18n::tf("error.exe_path", &[("err", &e)]))?)
        } else {
            None
        };
        let (cfg_key, _) = hkcu
            .create_subkey(REG_PATH)
            .map_err(|e| i18n::tf("error.auto_start_open", &[("err", &e)]))?;
        self.apply_auto_start_keys(&run_key, &cfg_key, enable, exe.as_deref(), |key, value| {
            key.set_value("auto_start", &value)
        })
    }

    /// 可测试版本：接收已打开的 Run/配置键与可注入的配置值写入函数。
    /// 仅当 Run 键与配置值都写入成功后才更新内存 `self.auto_start`。
    fn apply_auto_start_keys(
        &mut self,
        run_key: &RegKey,
        cfg_key: &RegKey,
        enable: bool,
        exe: Option<&Path>,
        write_cfg: impl FnOnce(&RegKey, u32) -> std::io::Result<()>,
    ) -> Result<(), String> {
        apply_auto_start_transaction(run_key, cfg_key, enable, exe, write_cfg)
            .map_err(|err| err.localized_message())?;
        self.auto_start = if enable { 1 } else { 0 };
        Ok(())
    }
}

/// 自启事务错误：保留底层 io 错误与现有本地化文案的映射关系。
#[derive(Debug)]
enum AutoStartError {
    ExePath(std::io::Error),
    Snapshot(std::io::Error),
    RunWrite(std::io::Error),
    RunDelete(std::io::Error),
    ConfigWrite(std::io::Error),
}

impl AutoStartError {
    fn localized_message(&self) -> String {
        match self {
            Self::ExePath(e) => i18n::tf("error.exe_path", &[("err", e)]),
            Self::Snapshot(e) | Self::RunWrite(e) | Self::ConfigWrite(e) => {
                i18n::tf("error.auto_start_write", &[("err", e)])
            }
            Self::RunDelete(e) => i18n::tf("error.auto_start_delete", &[("err", e)]),
        }
    }
}

/// 同一事务写 Run 值与配置键 `auto_start`：
/// - 开启：先写 Run 值，再写配置 1；任一失败按快照回滚两项。
/// - 关闭：先删 Run 值，再写配置 0；配置写失败恢复 Run 旧值与配置旧值。
fn apply_auto_start_transaction(
    run_key: &RegKey,
    cfg_key: &RegKey,
    enable: bool,
    exe: Option<&Path>,
    write_cfg: impl FnOnce(&RegKey, u32) -> std::io::Result<()>,
) -> Result<(), AutoStartError> {
    // 快照读取失败不能当作“值不存在”：否则写入阶段失败后回滚会误删
    // 原值。所有快照必须先成功读取（NotFound 才映射为 None），再开始修改。
    let old_run = registry_value_snapshot(run_key, RUN_VALUE).map_err(AutoStartError::Snapshot)?;
    let old_cfg =
        registry_value_snapshot(cfg_key, "auto_start").map_err(AutoStartError::Snapshot)?;
    if enable {
        let Some(exe) = exe else {
            return Err(AutoStartError::ExePath(std::io::Error::other(
                "缺少可执行文件路径",
            )));
        };
        run_key
            .set_value(RUN_VALUE, &auto_start_command(exe))
            .map_err(AutoStartError::RunWrite)?;
        if let Err(e) = write_cfg(cfg_key, 1) {
            logf!("[Config] 自启配置值写入失败（{e}），回滚 Run 与配置值");
            restore_registry_value(run_key, RUN_VALUE, old_run.as_ref());
            restore_registry_value(cfg_key, "auto_start", old_cfg.as_ref());
            return Err(AutoStartError::ConfigWrite(e));
        }
    } else {
        match run_key.delete_value(RUN_VALUE) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(AutoStartError::RunDelete(e)),
        }
        if let Err(e) = write_cfg(cfg_key, 0) {
            logf!("[Config] 自启配置值写入失败（{e}），回滚 Run 与配置值");
            restore_registry_value(run_key, RUN_VALUE, old_run.as_ref());
            restore_registry_value(cfg_key, "auto_start", old_cfg.as_ref());
            return Err(AutoStartError::ConfigWrite(e));
        }
    }
    Ok(())
}

/// 读取用于事务回滚的原始值。仅“值不存在”可视为 None；权限或其他读取
/// 错误必须在任何写入前返回，避免把未知旧值错误地当成不存在并在回滚时删除。
fn registry_value_snapshot(key: &RegKey, name: &str) -> std::io::Result<Option<RegValue<'static>>> {
    registry_value_snapshot_result(key.get_raw_value(name))
}

fn registry_value_snapshot_result(
    result: std::io::Result<RegValue<'static>>,
) -> std::io::Result<Option<RegValue<'static>>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound || e.raw_os_error() == Some(2) => {
            Ok(None)
        }
        Err(e) => Err(e),
    }
}

/// 尽力恢复注册表值的旧快照（原先不存在则删除）；回滚自身失败只记日志。
fn restore_registry_value(key: &RegKey, name: &str, old: Option<&RegValue<'static>>) {
    let result = match old {
        Some(value) => key.set_raw_value(name, value),
        None => match key.delete_value(name) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        },
    };
    if let Err(e) = result {
        logf!("[Config] 回滚注册表值 {name} 失败: {e}");
    }
}

/// Run 项命令行必须加引号：路径含空格时未加引号的 Run 项会被系统截断解析。
fn auto_start_command(exe: &Path) -> String {
    format!("\"{}\"", exe.display())
}

/// 事务式写注册表：写入闭包失败时把 `names` 对应的旧原始值写回（原先不存在
/// 的字段删除），保持注册表与写入前一致。回滚自身失败只记录日志，最终仍返回
/// 最初的写入错误（交给调用方提示用户）。
fn with_registry_rollback(
    key: &RegKey,
    names: &[&str],
    write: impl FnOnce() -> std::io::Result<()>,
) -> std::io::Result<()> {
    let old: Vec<(&str, Option<RegValue<'static>>)> = names
        .iter()
        .map(|name| registry_value_snapshot(key, name).map(|value| (*name, value)))
        .collect::<std::io::Result<_>>()?;
    match write() {
        Ok(()) => Ok(()),
        Err(err) => {
            logf!("[Config] 注册表写入失败（{err}），回滚已写字段");
            for (name, raw) in old {
                let rollback = match raw {
                    Some(value) => key.set_raw_value(name, &value),
                    None => match key.delete_value(name) {
                        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
                        _ => Ok(()),
                    },
                };
                if let Err(e) = rollback {
                    logf!("[Config] 回滚字段 {name} 失败: {e}");
                }
            }
            Err(err)
        }
    }
}

fn get_string(key: &RegKey, name: &str, default: &str) -> String {
    key.get_value(name).unwrap_or_else(|_| default.to_string())
}

fn get_dword(key: &RegKey, name: &str, default: u32) -> u32 {
    key.get_value(name).unwrap_or(default)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_port_keeps_valid_and_normalizes_invalid() {
        for p in [1u32, 80, 44044, 65535] {
            assert_eq!(sanitize_port(p), p, "合法端口必须原样保留");
        }
        // 0 / 越界 / 旧版本可能写入的怪值 → 回默认值
        for p in [0u32, 65536, 70000, u32::MAX] {
            assert_eq!(
                sanitize_port(p),
                DEFAULT_LISTEN_PORT,
                "非法端口 {p} 必须归一为默认值"
            );
        }
        // 发现端口被常驻发现服务占用，监听它必定失败：加载时必须归一，
        // 否则坏端口会一直留在注册表里，每次启动都 bind 失败。
        assert_eq!(
            sanitize_port(u32::from(crate::protocol::DISCOVER_PORT)),
            DEFAULT_LISTEN_PORT
        );
        // 归一后的值必须能安全地截断成 u16
        assert_eq!(sanitize_port(u32::MAX) as u16, DEFAULT_LISTEN_PORT as u16);
    }

    #[test]
    fn sanitize_water_target_keeps_zero_and_clamps_range() {
        // 0 是“未设置”哨兵，必须保留，否则环境变量覆盖失效
        assert_eq!(sanitize_water_target(0), 0);
        for v in [WATER_TARGET_MIN_MS, 120, 200, 300, WATER_TARGET_MAX_MS] {
            assert_eq!(sanitize_water_target(v), v);
        }
        assert_eq!(
            sanitize_water_target(WATER_TARGET_MIN_MS - 1),
            WATER_TARGET_MIN_MS
        );
        assert_eq!(
            sanitize_water_target(WATER_TARGET_MAX_MS + 1),
            WATER_TARGET_MAX_MS
        );
        assert_eq!(sanitize_water_target(u32::MAX), WATER_TARGET_MAX_MS);
    }

    #[test]
    fn device_id_string_parsing_keeps_decimal_16_digits_and_hex_with_letters() {
        assert_eq!(parse_device_id_str("12345"), Some(12345));
        assert_eq!(parse_device_id_str(" 42 "), Some(42));
        assert_eq!(parse_device_id_str("0xABCD"), Some(0xABCD));
        assert_eq!(parse_device_id_str("0X1f"), Some(0x1f));
        // 16 位纯数字按十进制：历史上按十进制写入的 REG_SZ 不得升级后变成 hex
        assert_eq!(parse_device_id_str("0000000000001234"), Some(1234));
        assert_eq!(
            parse_device_id_str("1234567890123456"),
            Some(1_234_567_890_123_456)
        );
        assert_eq!(parse_device_id_str("0000000000000000"), Some(0));
        // 含 a-f/A-F 的十六进制（含 Android 保存的无前缀 16 位 hex）按 hex
        assert_eq!(
            parse_device_id_str("0123456789abcdef"),
            Some(0x0123_4567_89ab_cdef)
        );
        assert_eq!(
            parse_device_id_str("1234567890ABCDEF"),
            Some(0x1234_5678_90AB_CDEF)
        );
        assert_eq!(parse_device_id_str("deadbeef"), Some(0xdead_beef));
        // 非 16 位的纯数字仍按十进制
        assert_eq!(
            parse_device_id_str("123456789012345"),
            Some(123_456_789_012_345)
        );
        assert_eq!(parse_device_id_str(""), None);
        assert_eq!(parse_device_id_str("not-a-number"), None);
        assert_eq!(parse_device_id_str("1234g"), None);
        assert_eq!(parse_device_id_str("0xzz"), None);
    }

    #[test]
    fn device_id_file_parsing_is_strict_16_hex() {
        // 写回文件总是 16 位无前缀 hex；读取必须固定按 hex，不能走十进制
        assert_eq!(parse_device_id_file_str("0000000000001234\n"), Some(0x1234));
        assert_eq!(
            parse_device_id_file_str("0123456789abcdef"),
            Some(0x0123_4567_89ab_cdef)
        );
        // 可选的 0x 前缀仍按 16 位 hex 解析
        assert_eq!(parse_device_id_file_str("0x0000000000001234"), Some(0x1234));
        assert_eq!(
            parse_device_id_file_str("0X0000000000001234\n"),
            Some(0x1234)
        );
        // 文件路径与 REG_SZ 通用语义不同：16 位纯数字也必须按 hex 读
        assert_eq!(
            parse_device_id_file_str("1234567890123456"),
            Some(0x1234_5678_9012_3456)
        );
        // 非 16 位 / 非 hex 内容拒绝，避免旧格式或损坏文件被误解释
        assert_eq!(parse_device_id_file_str("1234"), None);
        assert_eq!(parse_device_id_file_str("123456789012345"), None);
        assert_eq!(parse_device_id_file_str("000000000000123g"), None);
        assert_eq!(parse_device_id_file_str(""), None);
    }

    #[test]
    fn device_id_file_write_read_round_trips_hex_fallback() {
        use std::sync::atomic::{AtomicU64, Ordering};
        static COUNTER: AtomicU64 = AtomicU64::new(0);

        let dir = std::env::temp_dir().join(format!(
            "udp2cal-config-test-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let path = dir.join("nested").join(DEVICE_ID_FILE);
        struct Cleanup(PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let _cleanup = Cleanup(dir.clone());

        // 关键回归：全数字的 16 位 hex（含前导零）读回后必须保持原值
        for id in [
            0x0000_0000_0000_1234u64,
            0x0000_0000_0000_0001,
            0x0123_4567_89ab_cdef,
            0xffff_ffff_ffff_ffff,
        ] {
            write_device_id_file_at(&path, id).expect("写入设备 ID 回退文件");
            let content = std::fs::read_to_string(&path).unwrap();
            assert_eq!(content, format!("{id:016x}\n"));
            assert_eq!(
                read_device_id_file_at(&path),
                Some(id),
                "设备 ID {id:#x} 往返后漂移（文件内容 {content:?}）"
            );
        }
        // 全零 ID 非法：视为缺失
        write_device_id_file_at(&path, 0).unwrap();
        assert_eq!(read_device_id_file_at(&path), None);
        // 文件不存在 / 内容损坏：缺失而不是误解析
        assert_eq!(read_device_id_file_at(&dir.join("missing")), None);
        std::fs::write(&path, "garbage").unwrap();
        assert_eq!(read_device_id_file_at(&path), None);
    }

    #[test]
    fn listen_ip_sanitizer_accepts_valid_literals_and_rejects_garbage() {
        for ok in [
            "0.0.0.0",
            "127.0.0.1",
            " 192.168.1.20 ",
            "::1",
            "2001:db8::1",
            "localhost",
            "LOCALHOST",
            "my-host.example.com",
            // 合法 IPv6 文本最长 45 字符（含内嵌 IPv4），不得被主机名 40 字符上限误拒
            "ffff:ffff:ffff:ffff:ffff:ffff:192.168.1.1",
            "ffff:ffff:ffff:ffff:ffff:ffff:255.255.255.255",
            "2001:0db8:85a3:0000:0000:8a2e:0370:7334",
        ] {
            let want = ok.trim();
            assert_eq!(sanitize_listen_ip(ok), want, "{ok:?} 应保持合法地址");
        }
        assert_eq!("ffff:ffff:ffff:ffff:ffff:ffff:255.255.255.255".len(), 45);
        // 合理长度的多段主机名（总长 40）仍接受
        let host40 = format!("{}.{}", "a".repeat(20), "b".repeat(19));
        assert_eq!(host40.len(), 40);
        assert_eq!(sanitize_listen_ip(&host40), host40);
        // 超过 40 字符的主机名仍拒绝（IPv6 字面量已在上面单独验过）
        let bad = [
            "".to_string(),
            "   ".to_string(),
            "W".repeat(18),
            "a".repeat(41),
            "-bad.example.com".to_string(),
            "bad-.example.com".to_string(),
            "bad..example.com".to_string(),
            "bad host".to_string(),
            "127.0.0.1;calc".to_string(),
            "https://evil.example".to_string(),
            "host:44044".to_string(),
            "主机.example".to_string(),
            "a".repeat(63) + ".com",
            format!("{}.{}", "a".repeat(20), "b".repeat(20)),
            "ffff:ffff:ffff:ffff:ffff:ffff:192.168.1.1x".to_string(),
        ];
        for raw in bad {
            assert_eq!(
                sanitize_listen_ip(&raw),
                "0.0.0.0",
                "非法监听地址 {raw:?} 必须归一为默认值"
            );
        }
    }

    #[test]
    fn device_id_raw_types_are_read_without_silent_reset() {
        use winreg::enums::*;

        assert_eq!(
            parse_device_id_raw(REG_QWORD, &7u64.to_ne_bytes()),
            DeviceIdValue::Valid(7)
        );
        assert_eq!(
            parse_device_id_raw(REG_QWORD, &0u64.to_ne_bytes()),
            DeviceIdValue::Missing
        );
        // 长度不对/类型不支持：必须报告 Invalid 而不是静默当成 0
        assert!(matches!(
            parse_device_id_raw(REG_QWORD, &[1, 2, 3]),
            DeviceIdValue::Invalid(_)
        ));
        assert_eq!(
            parse_device_id_raw(REG_DWORD, &0x1234_5678u32.to_ne_bytes()),
            DeviceIdValue::Valid(0x1234_5678)
        );
        assert_eq!(
            parse_device_id_raw(REG_DWORD_BIG_ENDIAN, &0x1234_5678u32.to_be_bytes()),
            DeviceIdValue::Valid(0x1234_5678)
        );
        let utf16 = |s: &str| -> Vec<u8> {
            s.encode_utf16()
                .chain(std::iter::once(0))
                .flat_map(u16::to_le_bytes)
                .collect()
        };
        assert_eq!(
            parse_device_id_raw(REG_SZ, &utf16("123456789")),
            DeviceIdValue::Valid(123_456_789)
        );
        // REG_SZ 的 16 位纯数字保持十进制语义
        assert_eq!(
            parse_device_id_raw(REG_SZ, &utf16("1234567890123456")),
            DeviceIdValue::Valid(1_234_567_890_123_456)
        );
        assert_eq!(
            parse_device_id_raw(REG_EXPAND_SZ, &utf16("0x1F")),
            DeviceIdValue::Valid(31)
        );
        assert!(matches!(
            parse_device_id_raw(REG_SZ, &utf16("garbage")),
            DeviceIdValue::Invalid(_)
        ));
        assert!(matches!(
            parse_device_id_raw(REG_NONE, &[]),
            DeviceIdValue::Invalid(_)
        ));
    }

    #[test]
    fn choose_device_id_prefers_stable_sources_and_never_returns_zero() {
        let mut called = false;
        let (id, src) = choose_device_id(DeviceIdValue::Valid(7), Some(8), || {
            called = true;
            9
        });
        assert_eq!((id, src), (7, DeviceIdSource::Registry));
        assert!(!called, "注册表合法时不得调用生成器");

        assert_eq!(
            choose_device_id(DeviceIdValue::Missing, Some(8), || 9),
            (8, DeviceIdSource::File)
        );
        assert_eq!(
            choose_device_id(DeviceIdValue::Invalid("bad".into()), Some(8), || 9),
            (8, DeviceIdSource::File)
        );
        // 生成器返回 0 时必须继续生成，协议禁止全零设备 ID
        let mut seq = [0u64, 0, 0x55].into_iter();
        assert_eq!(
            choose_device_id(DeviceIdValue::Missing, None, || seq.next().unwrap()),
            (0x55, DeviceIdSource::Generated)
        );
        assert_eq!(
            choose_device_id(DeviceIdValue::Valid(0), None, || 0x77),
            (0x77, DeviceIdSource::Generated)
        );
    }

    #[test]
    fn auto_start_command_quotes_paths_with_spaces() {
        let exe = Path::new(r"C:\Program Files\UDP2CAL\udp2cal.exe");
        assert_eq!(
            auto_start_command(exe),
            r#""C:\Program Files\UDP2CAL\udp2cal.exe""#
        );
        assert_eq!(
            auto_start_command(Path::new(r"C:\UDP2CAL\udp2cal.exe")),
            r#""C:\UDP2CAL\udp2cal.exe""#
        );
    }

    #[test]
    fn registry_snapshot_only_treats_not_found_as_missing() {
        let missing = std::io::Error::new(std::io::ErrorKind::NotFound, "missing");
        assert!(
            registry_value_snapshot_result(Err(missing))
                .unwrap()
                .is_none()
        );

        let denied = std::io::Error::new(std::io::ErrorKind::PermissionDenied, "denied");
        assert_eq!(
            registry_value_snapshot_result(Err(denied))
                .unwrap_err()
                .kind(),
            std::io::ErrorKind::PermissionDenied
        );
    }

    #[test]
    fn registry_rollback_restores_previous_values_on_partial_failure() {
        use std::sync::atomic::{AtomicU32, Ordering};
        static COUNTER: AtomicU32 = AtomicU32::new(0);

        struct Cleanup(String);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = RegKey::predef(HKEY_CURRENT_USER).delete_subkey_all(&self.0);
            }
        }

        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let subkey = format!(
            "Software\\UDP2CAL-test-rollback-{}-{}",
            std::process::id(),
            n
        );
        let _cleanup = Cleanup(subkey.clone());
        let (key, _) = RegKey::predef(HKEY_CURRENT_USER)
            .create_subkey(&subkey)
            .expect("创建测试注册表键");
        key.set_value("keep", &7u32).unwrap();
        key.set_value("remove_me", &5u32).unwrap();

        // 模拟写了一半后失败：新增字段、改写字段、删除字段都应被回滚
        let res = with_registry_rollback(&key, &["keep", "added", "remove_me"], || {
            key.set_value("keep", &99u32)?;
            key.set_value("added", &"should_disappear")?;
            key.delete_value("remove_me")?;
            Err(std::io::Error::other("induced failure"))
        });
        assert!(res.is_err(), "写入错误必须原样返回");
        assert_eq!(key.get_value::<u32, _>("keep").unwrap(), 7);
        assert_eq!(key.get_value::<u32, _>("remove_me").unwrap(), 5);
        assert!(
            key.get_raw_value("added").is_err(),
            "原先不存在的字段在回滚后必须被删除"
        );

        // 成功路径不得改变写入结果
        with_registry_rollback(&key, &["keep"], || {
            key.set_value("keep", &11u32)?;
            Ok(())
        })
        .unwrap();
        assert_eq!(key.get_value::<u32, _>("keep").unwrap(), 11);
    }

    #[test]
    fn normalize_listen_ip_matches_start_validation_cases() {
        let host40 = format!("{}.{}", "a".repeat(20), "b".repeat(19));
        let ipv6_45 = "ffff:ffff:ffff:ffff:ffff:ffff:255.255.255.255";
        assert_eq!(host40.len(), 40);
        assert_eq!(ipv6_45.len(), 45);
        let cases: Vec<(&str, Option<&str>)> = vec![
            (" 127.0.0.1 ", Some("127.0.0.1")),
            ("::1", Some("::1")),
            (ipv6_45, Some(ipv6_45)),
            ("LOCALHOST", Some("LOCALHOST")),
            (" my-host.example.com ", Some("my-host.example.com")),
            (host40.as_str(), Some(host40.as_str())),
            ("bad host", None),
            ("singlelabel", None),
            ("-bad.example.com", None),
            ("a..b", None),
            ("", None),
            ("   ", None),
        ];
        for (raw, expected) in cases {
            let normalized = normalize_listen_ip(raw);
            assert_eq!(normalized.as_deref(), expected, "raw={raw:?}");
            match &normalized {
                Some(value) => assert_eq!(sanitize_listen_ip(raw), *value, "raw={raw:?}"),
                None => assert_eq!(sanitize_listen_ip(raw), "0.0.0.0", "raw={raw:?}"),
            }
        }
        // 超 40 字符主机名拒绝
        let too_long = format!("{}.{}", "a".repeat(20), "b".repeat(20));
        assert_eq!(normalize_listen_ip(&too_long), None);
        assert_eq!(sanitize_listen_ip(&too_long), "0.0.0.0");
        assert_eq!(
            normalize_listen_ip("ffff:ffff:ffff:ffff:ffff:ffff:192.168.1.1x"),
            None
        );
    }

    #[test]
    fn sync_device_id_file_if_needed_backfills_and_detects_write_failure() {
        use std::sync::atomic::{AtomicU64, Ordering};
        static COUNTER: AtomicU64 = AtomicU64::new(0);

        let dir = std::env::temp_dir().join(format!(
            "udp2cal-config-sync-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        struct Cleanup(PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let _cleanup = Cleanup(dir.clone());
        let path = dir.join("nested").join(DEVICE_ID_FILE);

        let id = 0x0123_4567_89ab_cdefu64;
        // 回退文件缺失：写入 16 位 hex 并返回 true
        assert_eq!(sync_device_id_file_if_needed(&path, id, None), Ok(true));
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            format!("{id:016x}\n")
        );
        assert_eq!(read_device_id_file_at(&path), Some(id));

        // 内容不同：覆盖为注册表 ID
        let old = 0x1111_2222_3333_4444u64;
        write_device_id_file_at(&path, old).unwrap();
        assert_eq!(
            sync_device_id_file_if_needed(&path, id, Some(old)),
            Ok(true)
        );
        assert_eq!(read_device_id_file_at(&path), Some(id));

        // 已一致：返回 false 且不触碰文件（哨兵内容保持不变）
        std::fs::write(&path, "sentinel\n").unwrap();
        assert_eq!(
            sync_device_id_file_if_needed(&path, id, Some(id)),
            Ok(false)
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "sentinel\n");

        // 写失败：目标路径是已存在目录 / 父路径是文件 -> Err 且不 panic
        let blocked = dir.join("blocked");
        std::fs::create_dir_all(&blocked).unwrap();
        assert!(sync_device_id_file_if_needed(&blocked, id, None).is_err());
        let parent_file = dir.join("not-a-dir");
        std::fs::write(&parent_file, "x").unwrap();
        assert!(
            sync_device_id_file_if_needed(&parent_file.join(DEVICE_ID_FILE), id, None).is_err()
        );
    }

    #[test]
    fn auto_start_transaction_writes_and_clears_run_and_config() {
        use std::sync::atomic::{AtomicU32, Ordering};
        static COUNTER: AtomicU32 = AtomicU32::new(0);

        struct Cleanup(String, String);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let hkcu = RegKey::predef(HKEY_CURRENT_USER);
                let _ = hkcu.delete_subkey_all(&self.0);
                let _ = hkcu.delete_subkey_all(&self.1);
            }
        }

        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let base = format!(
            "Software\\UDP2CAL-test-autostart-{}-{}",
            std::process::id(),
            n
        );
        let run_path = format!("{base}-run");
        let cfg_path = format!("{base}-cfg");
        let _cleanup = Cleanup(run_path.clone(), cfg_path.clone());
        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        let (run_key, _) = hkcu.create_subkey(&run_path).unwrap();
        let (cfg_key, _) = hkcu.create_subkey(&cfg_path).unwrap();

        let mut config = Config::default();
        let exe = Path::new(r"C:\Program Files\UDP2CAL\udp2cal.exe");
        config
            .apply_auto_start_keys(&run_key, &cfg_key, true, Some(exe), |key, value| {
                key.set_value("auto_start", &value)
            })
            .unwrap();
        assert_eq!(config.auto_start, 1);
        assert_eq!(
            run_key.get_value::<String, _>(RUN_VALUE).unwrap(),
            r#""C:\Program Files\UDP2CAL\udp2cal.exe""#
        );
        assert_eq!(cfg_key.get_value::<u32, _>("auto_start").unwrap(), 1);

        config
            .apply_auto_start_keys(&run_key, &cfg_key, false, None, |key, value| {
                key.set_value("auto_start", &value)
            })
            .unwrap();
        assert_eq!(config.auto_start, 0);
        let err = run_key.get_value::<String, _>(RUN_VALUE).unwrap_err();
        assert!(
            err.kind() == std::io::ErrorKind::NotFound || err.raw_os_error() == Some(2),
            "关闭自启后 Run 值应删除: {err}"
        );
        assert_eq!(cfg_key.get_value::<u32, _>("auto_start").unwrap(), 0);
    }

    #[test]
    fn auto_start_transaction_rolls_back_on_config_write_failure() {
        use std::sync::atomic::{AtomicU32, Ordering};
        static COUNTER: AtomicU32 = AtomicU32::new(0);

        struct Cleanup(String, String);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let hkcu = RegKey::predef(HKEY_CURRENT_USER);
                let _ = hkcu.delete_subkey_all(&self.0);
                let _ = hkcu.delete_subkey_all(&self.1);
            }
        }

        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let base = format!(
            "Software\\UDP2CAL-test-autostart-fail-{}-{}",
            std::process::id(),
            n
        );
        let run_path = format!("{base}-run");
        let cfg_path = format!("{base}-cfg");
        let _cleanup = Cleanup(run_path.clone(), cfg_path.clone());
        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        let (run_key, _) = hkcu.create_subkey(&run_path).unwrap();
        let (cfg_key, _) = hkcu.create_subkey(&cfg_path).unwrap();
        let exe = Path::new(r"C:\Program Files\UDP2CAL\udp2cal.exe");
        let old_cmd = r#""C:\Old\udp2cal.exe""#;

        // 场景 1：开启时配置值写入失败 → Run 旧值与配置旧值都恢复，内存不变
        run_key.set_value(RUN_VALUE, &old_cmd.to_string()).unwrap();
        cfg_key.set_value("auto_start", &0u32).unwrap();
        let mut config = Config {
            auto_start: 1,
            ..Config::default()
        };
        let res = config.apply_auto_start_keys(&run_key, &cfg_key, true, Some(exe), |_, _| {
            Err(std::io::Error::other("induced cfg write failure"))
        });
        assert!(res.is_err());
        assert_eq!(config.auto_start, 1, "失败时内存状态不得更新");
        assert_eq!(
            run_key.get_value::<String, _>(RUN_VALUE).unwrap(),
            old_cmd,
            "Run 值必须恢复为旧值"
        );
        assert_eq!(cfg_key.get_value::<u32, _>("auto_start").unwrap(), 0);

        // 场景 2：Run 原先不存在时，开启失败后 Run 值应恢复为缺失
        run_key.delete_value(RUN_VALUE).unwrap();
        cfg_key.set_value("auto_start", &1u32).unwrap();
        let mut config = Config {
            auto_start: 1,
            ..Config::default()
        };
        let res = config.apply_auto_start_keys(&run_key, &cfg_key, true, Some(exe), |_, _| {
            Err(std::io::Error::other("induced cfg write failure"))
        });
        assert!(res.is_err());
        assert!(
            run_key.get_value::<String, _>(RUN_VALUE).is_err(),
            "原先缺失的 Run 值回滚后仍应缺失"
        );
        assert_eq!(
            cfg_key.get_value::<u32, _>("auto_start").unwrap(),
            1,
            "配置旧值必须恢复"
        );

        // 场景 3：关闭时配置值写入失败 → 已删除的 Run 旧值恢复，内存不变
        run_key.set_value(RUN_VALUE, &old_cmd.to_string()).unwrap();
        cfg_key.set_value("auto_start", &1u32).unwrap();
        let mut config = Config {
            auto_start: 1,
            ..Config::default()
        };
        let res = config.apply_auto_start_keys(&run_key, &cfg_key, false, None, |_, _| {
            Err(std::io::Error::other("induced cfg write failure"))
        });
        assert!(res.is_err());
        assert_eq!(config.auto_start, 1, "失败时内存状态不得更新");
        assert_eq!(
            run_key.get_value::<String, _>(RUN_VALUE).unwrap(),
            old_cmd,
            "关闭失败时 Run 旧值必须恢复"
        );
        assert_eq!(cfg_key.get_value::<u32, _>("auto_start").unwrap(), 1);
    }

    #[test]
    fn load_language_from_normalizes_registry_value() {
        use std::sync::atomic::{AtomicU32, Ordering};
        static COUNTER: AtomicU32 = AtomicU32::new(0);

        struct Cleanup(String);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = RegKey::predef(HKEY_CURRENT_USER).delete_subkey_all(&self.0);
            }
        }

        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let subkey = format!("Software\\UDP2CAL-test-lang-{}-{}", std::process::id(), n);
        let _cleanup = Cleanup(subkey.clone());
        let (key, _) = RegKey::predef(HKEY_CURRENT_USER)
            .create_subkey(&subkey)
            .unwrap();

        assert_eq!(load_language_from(&key), "", "缺失 language 键跟随系统");
        for (raw, want) in [
            (" zh-CN ", "zh-CN"),
            ("ZH-cn", "zh-CN"),
            ("zh_CN", "zh-CN"),
            ("zh-TW", "zh-CN"),
            ("ja", "ja-JP"),
            ("en-GB", "en-US"),
            ("fr-FR", ""),
            ("  ", ""),
        ] {
            key.set_value("language", &raw.to_string()).unwrap();
            assert_eq!(load_language_from(&key), want, "raw={raw:?}");
        }
    }
}
