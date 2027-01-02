# audiopus（vendor 副本）

`audiopus` 0.3.0-rc.0 的本地副本。上游（crates.io / GitHub）长期停更（最新版仍是
0.3.0-rc.0），本仓库自行维护：`windows/Cargo.toml` 以路径依赖直接引用
`vendor/audiopus`，其再以路径依赖引用 `../audiopus_sys`，不再经 crates.io 解析或
`[patch.crates-io]` 重定向。**不要同步上游覆盖本目录**。

## 本地修改

相对上游 0.3.0-rc.0：

| 位置 | 修改 | 说明 |
|------|------|------|
| `coder/decoder.rs` | `Decoder::set_complexity(u8)` | Opus 1.5 新增的解码器复杂度接口（请求码 4010）；≥5 时启用 Deep PLC |
| `coder/encoder.rs` | `Encoder::set_dred_duration(i32)` | Opus 1.5 的 DRED 冗余时长（10ms 帧，0–100）；请求码取自 audiopus_sys 的 `ffi::OPUS_SET_DRED_DURATION_REQUEST` |
| `coder/encoder.rs` | 修复 `GenericCtl::phase_inversion_disabled` | 上游误用 SET 请求码读取（恒返回 false 且把设置改写为禁用），改为 GET 请求码 4047；补回归测试 |
| `packet.rs` | `packet::has_lbrr(Packet) -> Result<bool>` | 封装 libopus 1.6 的 `opus_packet_has_lbrr`（LBRR / 带内 FEC 判定），Windows 解码器不再手写 `extern "C"` |
| `packet.rs` | `Packet: Copy + Clone` | 借用包装仅含 `&[u8]`；解码器帧长预检可复用同一次校验结果 |
| `lib.rs` | 移除 `matches` 开发依赖 | 该 crate 已停止维护；测试改用内置 `assert_matches!` 宏（基于 std `matches!`） |
| `Cargo.toml` | 剪枝 + 路径依赖 | 删除无代码引用的 feature 表与 `matches` 依赖；`audiopus_sys` 改为 `path = "../audiopus_sys"` |

其余源码与上游一致（已升级至 edition 2024）。许可证见 [LICENSE.md](LICENSE.md)（ISC）。

## 配套

- 底层绑定与构建：`../audiopus_sys`（共享 Opus 源码树 `../../opus-src/`，由 `build.bat` 自动准备）
- 使用方式与参数语义：见 `docs/BUILD.md`「Opus ML 特性」一节
