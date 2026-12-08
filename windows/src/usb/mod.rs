//! USB（Android Open Accessory）链路。
//!
//! 分为三层：
//! - [`aoa`]：枚举、51/52/53 握手、配件设备的 Bulk 读写
//! - [`frame`]：Bulk 字节流上的长度前缀分帧（RTP 无长度字段，必须自己框）
//! - `driver`（下一步）：libwdi 内嵌的 WinUSB 驱动安装

pub mod aoa;
pub mod frame;
