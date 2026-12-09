//! USB（Android Open Accessory）链路。
//!
//! 分三层：
//! - [`aoa`]：枚举、51/52/53 握手、配件设备的 Bulk 读写
//! - [`driver`]：libwdi 内嵌的 WinUSB 绑定（内嵌 DLL，运行时释放后调用）
//! - [`frame`]：Bulk 字节流上的长度前缀分帧（RTP 无长度字段，必须自己框）
//!
//! 本模块被两个编译单元各自 include 一次（`main.rs` 与 `bin/aoa_selftest.rs`），
//! 单看任一单元都有大量“未使用”项，故在此子树关闭 dead_code 检查。
#![allow(dead_code)]

pub mod aoa;
pub mod driver;
pub mod frame;
pub mod progress;
pub mod tunnel;
