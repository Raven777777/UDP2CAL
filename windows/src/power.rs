//! Windows 电源与线程调度接入（P1）
//!
//! 本项目是常驻托盘/后台运行的接收端，仅靠 `SetThreadPriority` 不够：
//!   * Windows 11 的 EcoQoS 会把后台进程降频，声卡欠载表现为周期性卡顿；
//!   * 显示器关闭/系统空闲后，默认电源计划仍可能让系统进入低功耗或睡眠；
//!   * 单纯提高优先级不等于音频调度，MMCSS 才能给出正确的实时配额。
//!
//! 这里用两个守卫覆盖三类 API：[`ProcessPowerGuard`] 统一管理电源类 API
//! （`SetThreadExecutionState` 保持系统唤醒 + `SetProcessInformation` 关闭
//! EcoQoS 降频，并在退出时恢复原有节流状态）；[`MmcssGuard`] 只在当前线程
//! 注册 "Pro Audio" 任务，线程结束时 `AvRevertMmThreadCharacteristics`。
//!
//! 所有失败路径只告警、不阻断启动：MMCSS 注册失败回退到
//! `THREAD_PRIORITY_HIGHEST`（再失败告警并保持当前优先级）；电源类 API 失败
//! 保持系统默认策略。

use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::Power::{
    ES_CONTINUOUS, ES_SYSTEM_REQUIRED, EXECUTION_STATE, SetThreadExecutionState,
};
use windows::Win32::System::Threading::{
    AvRevertMmThreadCharacteristics, AvSetMmThreadCharacteristicsW, GetCurrentProcess,
    GetCurrentThread, GetProcessInformation, PROCESS_POWER_THROTTLING_CURRENT_VERSION,
    PROCESS_POWER_THROTTLING_EXECUTION_SPEED, PROCESS_POWER_THROTTLING_STATE,
    ProcessPowerThrottling, SetProcessInformation, SetThreadPriority, THREAD_PRIORITY_HIGHEST,
};
use windows::core::w;

use crate::{defer_logf, logf};

/// 进程级电源守卫：保持系统唤醒 + 关闭 EcoQoS 执行速度节流。
///
/// 必须在主线程创建并持有到进程退出：`SetThreadExecutionState` 的
/// `ES_CONTINUOUS` 状态绑定在调用线程上，线程退出即失效。
pub struct ProcessPowerGuard {
    execution_state_set: bool,
    throttling_original_state: Option<PROCESS_POWER_THROTTLING_STATE>,
    /// 使本类型 `!Send`/`!Sync`：必须在主线程创建并持有到进程退出，
    /// 保证 Drop 与 acquire 在同一线程执行。
    _not_send: std::marker::PhantomData<*const ()>,
}

impl ProcessPowerGuard {
    pub fn acquire() -> Self {
        // 只要求系统保持唤醒，不加 ES_DISPLAY_REQUIRED：屏幕仍可关闭省电，
        // 但不会因空闲进入睡眠导致流中断。
        // SAFETY: 无指针参数；返回 0 表示调用失败。
        let execution_state_set =
            unsafe { SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED) }
                != EXECUTION_STATE(0);
        if !execution_state_set {
            logf!("[Power] SetThreadExecutionState 失败，系统仍可能休眠");
        }

        // 先读取完整原状态，退出时逐字段恢复；否则盲目重新打开节流会覆盖
        // 进程进入守卫前已有的显式电源策略。Win10 1709+ 才支持，旧系统/策略
        // 拒绝查询时不改 EcoQoS，避免无法可靠恢复。
        let mut previous_state = PROCESS_POWER_THROTTLING_STATE {
            Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
            ..Default::default()
        };
        // SAFETY: GetCurrentProcess 返回伪句柄（无需关闭），结构体指针与
        // 声明长度严格对应。
        let previous_state_read = unsafe {
            GetProcessInformation(
                GetCurrentProcess(),
                ProcessPowerThrottling,
                &mut previous_state as *mut _ as *mut core::ffi::c_void,
                std::mem::size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
            )
            .is_ok()
        };
        let throttling_original_state = if previous_state_read {
            let state = disable_execution_speed(previous_state);
            // SAFETY: GetCurrentProcess 返回伪句柄；state 的类型和长度匹配 API。
            let disabled = unsafe {
                SetProcessInformation(
                    GetCurrentProcess(),
                    ProcessPowerThrottling,
                    &state as *const _ as *const core::ffi::c_void,
                    std::mem::size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
                )
                .is_ok()
            };
            disabled.then_some(previous_state)
        } else {
            None
        };
        if throttling_original_state.is_none() {
            logf!("[Power] EcoQoS 状态读取或关闭失败，保持系统原策略，后台运行时可能被降频");
        } else if execution_state_set {
            logf!("[Power] 已保持系统唤醒并关闭 EcoQoS 降频");
        } else {
            logf!("[Power] 已关闭 EcoQoS 降频，但未能保持系统唤醒");
        }

        Self {
            execution_state_set,
            throttling_original_state,
            _not_send: std::marker::PhantomData,
        }
    }
}

impl Drop for ProcessPowerGuard {
    fn drop(&mut self) {
        if self.execution_state_set {
            // SAFETY: 无指针参数；ES_CONTINUOUS 单独调用即恢复默认电源行为。
            unsafe {
                SetThreadExecutionState(ES_CONTINUOUS);
            }
        }
        if let Some(state) = self.throttling_original_state {
            // SAFETY: 同 acquire；传回的状态是进入守卫前由 GetProcessInformation
            // 取得的完整快照，失败时进程即将退出。
            unsafe {
                let _ = SetProcessInformation(
                    GetCurrentProcess(),
                    ProcessPowerThrottling,
                    &state as *const _ as *const core::ffi::c_void,
                    std::mem::size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
                );
            }
        }
    }
}

/// 当前线程的 MMCSS "Pro Audio" 注册。句柄在 Drop 时成对归还。
pub struct MmcssGuard {
    handle: Option<HANDLE>,
}

impl MmcssGuard {
    pub fn acquire(label: &str) -> Self {
        let mut task_index = 0u32;
        // SAFETY: 任务名由 w! 生成静态 NUL 结尾 UTF-16；task_index 可写。
        match unsafe { AvSetMmThreadCharacteristicsW(w!("Pro Audio"), &mut task_index) } {
            Ok(handle) => {
                defer_logf!("[{label}] 已注册 MMCSS Pro Audio（task index {task_index}）");
                Self {
                    handle: Some(handle),
                }
            }
            Err(e) => {
                defer_logf!("[{label}] MMCSS 注册失败（{e}），回退到 THREAD_PRIORITY_HIGHEST");
                Self { handle: None }
            }
        }
    }
}

impl Drop for MmcssGuard {
    fn drop(&mut self) {
        if let Some(handle) = self.handle.take() {
            // SAFETY: handle 只由本守卫持有，且每次 acquire 对应一次 revert。
            let _ = unsafe { AvRevertMmThreadCharacteristics(handle) };
        }
    }
}

/// 提升当前线程的音频调度优先级。
///
/// 优先注册 MMCSS "Pro Audio"；失败（音频服务被裁剪/组策略限制）时回退到
/// `THREAD_PRIORITY_HIGHEST`，再失败只告警、不改变控制流。
///
/// 返回的守卫必须在线程存活期间持有：Drop 时成对归还 MMCSS 句柄。
pub(crate) fn boost_current_thread(label: &str, role: &str) -> MmcssGuard {
    let mmcss = MmcssGuard::acquire(label);
    if mmcss.handle.is_none() {
        // SAFETY: GetCurrentThread 返回伪句柄，不转移所有权、无需关闭。
        unsafe {
            if let Err(e) = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST) {
                defer_logf!("[{label}] {role}提权失败（{e}），继续用默认优先级");
            }
        }
    }
    mmcss
}

fn disable_execution_speed(
    mut state: PROCESS_POWER_THROTTLING_STATE,
) -> PROCESS_POWER_THROTTLING_STATE {
    state.ControlMask |= PROCESS_POWER_THROTTLING_EXECUTION_SPEED;
    state.StateMask &= !PROCESS_POWER_THROTTLING_EXECUTION_SPEED;
    state
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::Threading::PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION;

    #[test]
    fn disabling_execution_speed_preserves_other_process_throttling_bits() {
        let original = PROCESS_POWER_THROTTLING_STATE {
            Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
            ControlMask: PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION,
            StateMask: PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION,
        };
        let disabled = disable_execution_speed(original);

        assert_eq!(
            disabled.ControlMask,
            PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION
                | PROCESS_POWER_THROTTLING_EXECUTION_SPEED
        );
        assert_eq!(
            disabled.StateMask,
            PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION
        );
        // Guard stores and later restores this exact snapshot, including whether
        // ExecutionSpeed was controlled or enabled before acquisition.
        assert_eq!(
            original.ControlMask,
            PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION
        );
        assert_eq!(
            original.StateMask,
            PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION
        );
    }

    #[test]
    fn disabling_execution_speed_clears_a_previously_enabled_throttle_bit() {
        let original = PROCESS_POWER_THROTTLING_STATE {
            Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
            ControlMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
            StateMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
        };
        let disabled = disable_execution_speed(original);
        assert_eq!(disabled.ControlMask, original.ControlMask);
        assert_eq!(disabled.StateMask, 0);
        assert_eq!(original.StateMask, PROCESS_POWER_THROTTLING_EXECUTION_SPEED);
    }
}
