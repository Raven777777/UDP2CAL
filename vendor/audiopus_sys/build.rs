#![deny(rust_2018_idioms)]

use std::{
    env,
    path::{Path, PathBuf},
};

/// 解析要构建的 Opus 源码树。
///
/// 优先级：
/// 1. `OPUS_SOURCE_DIR` 环境变量（显式覆盖）
/// 2. `<repo>/opus-src` —— 仓库根共享源码树（Opus 1.6.1，不入库，由
///    `build.bat` 自动拉取并校验；相对本 crate 即 `../../opus-src`）
///
/// 本副本只支持静态链接（Windows 端唯一用法）：上游的 pkg-config /
/// 动态库 / 外部预编译库 / bindgen 重新生成绑定分支均已剪除。
fn opus_source_path() -> PathBuf {
    if let Ok(dir) = env::var("OPUS_SOURCE_DIR") {
        if !dir.is_empty() {
            return PathBuf::from(dir);
        }
    }

    if let Ok(manifest_dir) = env::var("CARGO_MANIFEST_DIR") {
        return Path::new(&manifest_dir).join("../../opus-src");
    }

    PathBuf::from("../../opus-src")
}

fn main() {
    println!("cargo:rerun-if-env-changed=OPUS_SOURCE_DIR");

    let opus_source = opus_source_path();
    let opus_path = opus_source.canonicalize().unwrap_or_else(|err| {
        panic!(
            "Opus 源码树不存在：{}（{err}）。请先运行 build.bat win 自动准备 opus-src，\
             或设置 OPUS_SOURCE_DIR 指向 Opus 源码目录",
            opus_source.display()
        )
    });
    if !opus_path.join("CMakeLists.txt").is_file() {
        panic!(
            "Opus 源码树缺少 CMakeLists.txt：{}（OPUS_SOURCE_DIR 是否指向了错误目录？）",
            opus_path.display()
        );
    }
    println!(
        "cargo:rerun-if-changed={}",
        opus_source.join("CMakeLists.txt").display()
    );
    println!("cargo:info=Opus source path used: {:?}.", opus_path);
    println!("cargo:info=Building Opus via CMake.");

    // 始终以 Release 配置构建 Opus：
    // dev profile 下 CMake 默认 Debug (/MDd)，其引入的 CRT 调试符号
    // （如 __imp__CrtDbgReportW）与 rustc 链接的 /MD 发行版 CRT 不兼容。
    // 注意传给 CMake 的必须是未规范化路径：canonicalize 在 Windows 上会
    // 加上 `\\?\` 前缀，MSBuild/CMake 无法打开该形式下的源文件。
    let mut config = cmake::Config::new(&opus_source);
    config.profile("Release");
    // ML 特性：只启用 Deep PLC（解码端神经网络丢包隐藏）。
    // DRED 关闭：本项目接收端没有 DRED 解析/恢复路径，编码端单方面打开
    // 只会增加码率与构建体积。OSCE / QEXT 同样保持关闭。
    config.define("OPUS_DEEP_PLC", "ON");
    config.define("OPUS_DRED", "OFF");
    config.define("OPUS_OSCE", "OFF");
    // 只需要静态库 opus.lib：显式关闭测试/示例程序/共享库，避免外部环境
    // （例如 BUILD_TESTING=ON）把额外目标带进构建。
    config.define("OPUS_BUILD_TESTING", "OFF");
    config.define("OPUS_BUILD_PROGRAMS", "OFF");
    config.define("OPUS_BUILD_SHARED_LIBRARY", "OFF");
    let opus_build_dir = config.build();

    println!(
        "cargo:info=Linking Opus as static lib: {}",
        opus_build_dir.display()
    );
    println!("cargo:rustc-link-lib=static=opus");
    println!("cargo:rustc-link-search=native={}/lib", opus_build_dir.display());
}
