# tools/ —— 验证与测量工具

与构建无关、可以单独运行的诊断工具。三者互不依赖，各自带 README/脚本。

| 目录 | 用途 | 起点 | 依赖 |
|---|---|---|---|
| `aoatest/` | **USB（AOA）链路验证套件**：握手探针、逐帧回显、吞吐/时序测试、最小回显 APK | `aoatest/run_test.ps1`、`aoatest/README.md` | Python 3 + pyusb、Android SDK（出 APK 时） |
| `probe/` | RTP / 音频链路测量探针（Rust）：抓包统计、抖动与丢包分析 | `probe/measure.ps1`、`probe/analyze.ps1` | Rust、Windows |
| `wifitest/` | Wi-Fi 连通性调试页（手机端 + PC 端各一页），排查局域网/组播问题 | `wifitest/start.bat`、`wifitest/README.md` | Python 3 + `wifitest/requirements.txt` |

## 约定

- 每个工具目录内自带 `README.md` 说明用法与前置条件；跨工具共享的步骤写在本文档。
- 产物（`target/`、`*.csv`、APK、日志）一律不入库，由各目录的 `.gitignore` / 根 `.gitignore` 排除。
- 这些工具**不参与** `build.bat` 的构建流程，删掉它们不影响发布产物。

## 相关文档

- USB 链路架构与实测数据：[docs/USB_LINK.md](../docs/USB_LINK.md)
- 协议规范：[docs/PROTOCOL_V3_RTP.md](../docs/PROTOCOL_V3_RTP.md)
