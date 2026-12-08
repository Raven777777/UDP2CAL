# scripts/ —— 构建与环境脚本

构建系统的 Python 实现与单测。**与运行时功能无关**，只是把编译、依赖拉取、
ADB 操作、环境体检等重复劳动脚本化。入口始终是仓库根的 `build.bat`。

```
scripts/
├─ build.py          # 构建入口（build.bat 转发到这里）：win / android / adb / doctor / opus
├─ udp2cal/          # 实现包
│  ├─ env.py         # 环境探测（Rust / JDK / SDK / NDK / CMake 版本）
│  ├─ deps.py        # 依赖拉取与校验（Opus 源码、Rust target 等）
│  ├─ opus.py        # Opus 源码树下载 / SHA256 校验 / 本地补丁
│  ├─ android.py     # Gradle 调用与 APK 产物处理
│  ├─ windows_build.py # cargo 调用与 PE 资源
│  ├─ adb.py         # ADB 安装 / 日志 / 权限
│  ├─ proxy.py       # 网络代理探测（下载依赖走系统代理）
│  ├─ config.py      # 构建选项
│  ├─ logger.py      # 彩色输出与阶段计时
│  ├─ runner.py      # 子进程执行与错误汇总
│  └─ build_common.py
├─ deps/
│  └─ build-libwdi.ps1   # 从上游源码重建 vendor/libwdi/x86_64/libwdi.dll（LGPL 合规/升级用）
├─ tests/            # pytest 单测（test_build / test_deps / test_env / test_* 等）
├─ logs/             # 构建日志（不入库）
└─ .cache/           # 下载缓存，含 Opus 源码包（不入库）
```

## 常用命令

```bat
build.bat                          :: 交互式菜单
build.bat doctor --fix             :: 环境体检并自动修复
build.bat win --release            :: Windows 接收端
build.bat android --abi arm64-v8a --release
python -m pytest scripts/tests     :: 跑构建系统单测
pwsh -File scripts/deps/build-libwdi.ps1   :: 重建内嵌 WinUSB 驱动库
```

> 验证/测量类工具（AOA 测试套件、RTP 探针、Wi-Fi 调试页）不在本目录，
> 见 [tools/](../tools/README.md)。
