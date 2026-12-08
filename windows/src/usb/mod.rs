//! USB（Android Open Accessory）链路。
//!
//! 分三层：
//! - [`aoa`]：枚举、51/52/53 握手、配件设备的 Bulk 读写
//! - [`driver`]：libwdi 内嵌的 WinUSB 绑定（内嵌 DLL，运行时释放后调用）
//! - [`frame`]：Bulk 字节流上的长度前缀分帧（RTP 无长度字段，必须自己框）

pub mod aoa;
pub mod driver;
pub mod frame;
pub mod tunnel;
