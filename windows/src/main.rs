// UDP2CAL Windows 接收端 - 局域网音频串流
// 双状态机架构 + P2P 独占通信系统
#![windows_subsystem = "windows"]

mod app;
mod audio;
mod capture;
mod config;
mod decoder;
mod diag;
mod firewall;
mod hires;
mod i18n;
mod logger;
mod net;
mod power;
mod protocol;
mod session;
mod tray;
mod ui;

fn main() -> Result<(), iced::Error> {
    let result = app::run();
    if let Err(e) = &result {
        // `app::run` 内的 iced 事件循环错误此前直接作为返回值落给 Windows
        // 子系统（无控制台、无落盘），现场无任何线索。这里补一条日志；
        // 若错误发生在 logger 初始化之前，则先尝试初始化再写入（best-effort）。
        if logger::path().is_none() {
            logger::init();
        }
        logf!("[Main] 应用退出（iced 事件循环错误）：{e}");
        // Release 构建下 `logf!` 被编译期删除（logger::ENABLED=false），GUI
        // 子系统也没有控制台；这里再 best-effort 写一次 stderr 供命令行调试。
        // 不能用 `eprintln!`：控制台句柄无效时 std 的 print 宏写失败会 panic
        // （与 logger 的安全约定冲突），因此显式忽略写入错误。
        let line = format!("UDP2CAL 退出：{e}\n");
        let _ = std::io::Write::write_all(&mut std::io::stderr(), line.as_bytes());
    }
    result
}
