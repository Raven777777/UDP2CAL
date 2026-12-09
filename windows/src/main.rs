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
mod usb;

fn main() -> Result<(), iced::Error> {
    // 提升后的子进程入口：只动 USB 驱动，不建 GUI（窗口与托盘都不需要）
    let driver_cli = std::env::args().find(|arg| {
        arg == "--usb-install-driver" || arg == "--usb-uninstall-driver"
    });
    if let Some(arg) = driver_cli {
        if arg == "--usb-uninstall-driver" {
            usb::driver::run_elevated_uninstall_cli();
        } else {
            usb::driver::run_elevated_install_cli();
        }
        return Ok(());
    }
    app::run()
}
