# VB-Cable 环回延迟测量

测量 **VB-Cable Input（播放端点）→ VB-Cable Output（采集端点）** 的基准延迟，用于给 Windows 输出链路提供实测数据。

## 运行

```bash
pip install -r requirements.txt
python measure_latency.py --selftest          # 离线自检，不需要声卡
python measure_latency.py                     # WASAPI shared，默认 1 次
python measure_latency.py --runs 3            # 重复 3 次
python measure_latency.py --mode shared       # 默认；也支持 excl / ks / all
python measure_latency.py --input 30 --output 27
```

- 依赖：Python 3.8+、`numpy`、`sounddevice`。
- 默认自动按名称查找 WASAPI 的 `CABLE Output`（采集）和 `CABLE Input`（播放）；找不到时用 `--input/--output` 指定设备索引。
- 脚本向 `CABLE Input` 播放 300→6000 Hz 扫频（chirp，50 ms，放在 0.5 s 处），同时从 `CABLE Output` 采集；
  互相关定位采集到的 chirp，再用 PortAudio 回调时间戳（`outputBufferDacTime` / `inputBufferAdcTime`）换算延迟。
- 输出每行：`延迟 ms (样本数), peak_smp, conf`；每组末尾打印 `min/avg/max` 汇总。

## 测量口径与注意事项

- **WASAPI shared**（默认）：数值包含 VB-Cable 驱动内部延迟 + Windows 音频引擎缓冲 + 应用流缓冲，是普通应用实际能感受到的延迟。
- **WASAPI exclusive**：VB-Cable 端点不支持（报 Invalid sample rate / Invalid device），脚本会打印 `FAIL` 并跳过。
- **WDM-KS**：`--mode ks`，PortAudio 的 KS 时间戳不可靠（实测出现过负值），只作探索用，不要当基准。
- 回调时间戳存在约 ±10–20 ms 的系统性偏差/抖动，绝对值适合做**同一机器的前后对比**；不要当作“物理延迟”与其他设备横向比较。
- 测量时没有其他程序持续占用 VB-Cable 端点。

## VB-Cable 延迟参数

VB-Cable 的延迟由注册表控制，两个位置都要改且保持一致：

- `HKLM\SOFTWARE\VB-Audio\Cable`
- `HKLM\SOFTWARE\WOW6432Node\VB-Audio\Cable`

| 值名 | 含义 | 出厂默认 | 说明 |
| --- | --- | --- | --- |
| `VBAudioCableWDM_Latency` | 当前延迟（样本） | `7168`（≈149 ms @48 kHz） | 控制面板选项：3×128=384、3×256=768、3×512=1536、3×768=2304、3×1024=3072、3×2048=6144、7168、3×4096=12288、3×8192=24576 |
| `VBAudioCableWDM` | Max Latency（内部最大缓冲） | `7168` | 控制面板选项 4096–32768；标注需要重启 |
| `VBAudioCableWDM_SR` | 内部采样率 | `48000` | 建议与 Windows 端点默认格式（48 kHz/16-bit）一致，避免重采样 |
| `VBAudioCableWDM_LoopBack` | Enable Loopback Streaming | `0` | 正常路由开关保持默认 |
| `VBAudioCableWDM_VolCtl` | Windows Volume Control | `0` | 保持 0 减少额外处理 |

修改方法（管理员）：

```powershell
# 例：当前延迟改为 768 样本（3×256）
foreach ($k in 'HKLM:\SOFTWARE\VB-Audio\Cable','HKLM:\SOFTWARE\WOW6432Node\VB-Audio\Cable') {
  Set-ItemProperty $k -Name VBAudioCableWDM_Latency -Type DWord -Value 768
}
```

**实测结论：**

- **改延迟参数必须重启 Windows 才真正生效**；`pnputil /restart-device ROOT\MEDIA\0000` 或设备管理器禁用/启用都不够，
  重启前测到的数值仍是开机时的旧延迟（本次调 768 后未重启复测，结果仍与 3072 时一致）。
- **`Latency=384`（3×128）在 WASAPI shared 模式下完全静音**：Windows 共享引擎默认周期是 480 样本（48 kHz/10 ms），
  384 小于单次处理块。只适合按 ≤128 帧小块送数据的应用（WASAPI low-latency/exclusive、ASIO、KS）。
- `Latency=768`（3×256）在 shared 模式下工作正常（声音验证通过），是共享模式下的安全低值。
- 控制面板（`VBCABLE_ControlPanel.exe`）的 “Reset settings to initial state” 可恢复出厂默认。

## 本机基准数据（2026-12-27，WASAPI shared，VB-Cable 45 / 驱动 3.3.1.7，48 kHz，16-bit/2ch 端点默认格式）

均为**重启前**测得，因此实际生效配置仍是开机时的 `Latency=3072`：

| 配置（注册表值） | 结果 |
| --- | --- |
| 调参前原始值：`Latency=3072` / `Max=7168` | 约 **98–114 ms**（多次平均 ~103 ms） |
| 出厂默认：`Latency=7168` / `Max=7168`（写入后未重启） | 9 次：94.6–120.7 ms，平均约 106 ms |
| `Latency=768` / `Max=4096`（写入后未重启） | 约 93–109 ms，与上面一致（未生效） |
| `Latency=384` / `Max=4096` | shared 模式静音，无输出 |

> 重启后重测命令：`python measure_latency.py --runs 3 --mode shared`。
> 预期 768（3×256，16 ms）或 7168（≈149 ms）生效后，延迟数值会有明显变化；
> 若需要更低延迟，优先试 768，再按应用实际块大小考虑 384。
