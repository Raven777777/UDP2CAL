# audiopus_sys（vendor 副本）

`audiopus_sys` 0.2.2 的本地副本。上游长期停更（最新版仍是 0.2.2，绑定停留在
Opus 1.3.1），本仓库自行维护：由 `vendor/audiopus` 以路径依赖引用，不再经
crates.io 解析。**不要同步上游覆盖本目录**。

## 本地修改

相对上游 0.2.2：

1. **构建脚本（`build.rs`）**：
   - 解析 Opus 源码树：优先 `OPUS_SOURCE_DIR`，默认回落到仓库根共享源码树
     `../../opus-src`（Opus 1.6.1，不入库，由 `build.bat` 自动拉取并校验）；
     源码树缺失或缺少 `CMakeLists.txt` 时给出可操作的 panic 提示，并声明
     `rerun-if-env-changed=OPUS_SOURCE_DIR` 与 `rerun-if-changed=<CMakeLists.txt>`。
   - CMake 配置：强制 `CMAKE_BUILD_TYPE=Release`（dev profile 下默认 Debug /MDd
     会引入 `__imp__CrtDbgReportW` 等调试 CRT 符号，与 rustc 的 /MD 不兼容）；
     `OPUS_DEEP_PLC=ON`，`OPUS_DRED=OFF`、`OPUS_OSCE=OFF`（QEXT 随 OSCE 关闭）；
     显式关闭 `OPUS_BUILD_TESTING` / `OPUS_BUILD_PROGRAMS` /
     `OPUS_BUILD_SHARED_LIBRARY`，只构建并静态链接 `opus.lib`。
   - 剪枝上游分支：删除 `pkg-config`、动态库、外部预编译库（`LIBOPUS_LIB_DIR` 等）、
     `generate_binding`（bindgen；上游 `src/wrapper.h` 本就不在本副本中）以及
     `static`/`dynamic` feature；构建依赖仅剩 `cmake`。
2. **FFI 绑定（`src/lib.rs`）**：保留上游基于 Opus 1.3.1 头文件生成的绑定，并按
   Opus 1.6.1 头文件补齐本项目用到的声明：
   - 请求码 `OPUS_SET/GET_DRED_DURATION`（4050/4051）、`OPUS_SET_DNN_BLOB`（4052）、
     `OPUS_SET/GET_OSCE_BWE`（4054/4055）、`OPUS_SET/GET_QEXT`（4056/4057）、
     `OPUS_SET/GET_IGNORE_EXTENSIONS`（4058/4059）
   - `OPUS_APPLICATION_RESTRICTED_SILK` / `OPUS_APPLICATION_RESTRICTED_CELT`（2052/2053）
   - `opus_packet_has_lbrr`（libopus 1.6 导出，供 `audiopus::packet::has_lbrr` 使用）

其余源码与上游一致。许可证见 [LICENSE.md](LICENSE.md)（ISC）。
