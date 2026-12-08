//! Bulk 字节流分帧：`u16 LE 长度前缀 + 负载`。
//!
//! 为什么必须自己框：Bulk 是**字节流**，没有消息边界；RTP 头也不带长度，
//! Opus 负载长度可变。协议层（`udp2cal_protocol`）只关心 RTP 包本身。
//!
//! USB 传输本身可靠有序，所以这里不做魔数/校验/重同步——坏帧就是逻辑 bug，
//! 长度越界直接丢弃并记录，不做花哨的字节级重扫（那只会把 bug 藏起来）。

/// 单帧上限。RTP + Opus 正常远小于此；越界视为流已错位。
pub const MAX_FRAME: usize = 8192;
/// 长度前缀字节数
pub const HEADER: usize = 2;

/// 判断长度是否可信。
pub fn length_ok(len: usize) -> bool {
    len > 0 && len <= MAX_FRAME
}

/// 把一帧追加进发送缓冲（便于微批合并后一次 bulk 写）。
pub fn encode_into(payload: &[u8], out: &mut Vec<u8>) -> bool {
    if !length_ok(payload.len()) {
        return false;
    }
    out.extend_from_slice(&(payload.len() as u16).to_le_bytes());
    out.extend_from_slice(payload);
    true
}

/// 接收方向的分帧器：`push` 累积字节，`next` 取出完整帧。
#[derive(Default)]
pub struct FrameReader {
    buf: Vec<u8>,
}

impl FrameReader {
    pub fn new() -> Self {
        Self { buf: Vec::new() }
    }

    pub fn push(&mut self, data: &[u8]) {
        self.buf.extend_from_slice(data);
    }

    /// 当前未成帧的字节数（用于水位/诊断）
    pub fn pending(&self) -> usize {
        self.buf.len()
    }

    /// 取出一帧；不足一帧返回 None。
    /// 长度前缀非法时返回 `Some(Err(..))` 并把缓冲清空——流已错位，继续解析
    /// 只会产生更多错误帧。
    pub fn next(&mut self) -> Option<Result<Vec<u8>, String>> {
        if self.buf.len() < HEADER {
            return None;
        }
        let len = u16::from_le_bytes([self.buf[0], self.buf[1]]) as usize;
        if !length_ok(len) {
            let bad = self.buf.len();
            self.buf.clear();
            return Some(Err(format!("帧长度非法 ({len})，已丢弃 {bad} 字节缓冲")));
        }
        if self.buf.len() < HEADER + len {
            return None;
        }
        let frame = self.buf[HEADER..HEADER + len].to_vec();
        self.buf.drain(..HEADER + len);
        Some(Ok(frame))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_single_frame() {
        let mut wire = Vec::new();
        assert!(encode_into(b"hello", &mut wire));
        let mut reader = FrameReader::new();
        reader.push(&wire);
        assert_eq!(reader.next().unwrap().unwrap(), b"hello");
        assert!(reader.next().is_none());
        assert_eq!(reader.pending(), 0);
    }

    #[test]
    fn split_and_batched_frames() {
        let mut wire = Vec::new();
        encode_into(b"aaa", &mut wire);
        encode_into(b"bbbb", &mut wire);
        let mut reader = FrameReader::new();
        // 逐字节喂入：必须能跨任意切分还原出两帧
        for byte in &wire {
            reader.push(std::slice::from_ref(byte));
        }
        assert_eq!(reader.next().unwrap().unwrap(), b"aaa");
        assert_eq!(reader.next().unwrap().unwrap(), b"bbbb");
        assert!(reader.next().is_none());
    }

    #[test]
    fn rejects_zero_and_oversized() {
        assert!(!length_ok(0));
        assert!(!length_ok(MAX_FRAME + 1));
        assert!(length_ok(1) && length_ok(MAX_FRAME));

        let mut reader = FrameReader::new();
        reader.push(&[0u8, 0u8]); // len = 0 非法
        assert!(reader.next().unwrap().is_err());
        assert_eq!(reader.pending(), 0);

        let mut reader = FrameReader::new();
        reader.push(&(MAX_FRAME as u16 + 1).to_le_bytes());
        assert!(reader.next().unwrap().is_err());
    }

    #[test]
    fn waits_for_full_payload() {
        let mut reader = FrameReader::new();
        reader.push(&[5u8, 0u8, b'a']);
        assert!(reader.next().is_none(), "负载未齐不能出帧");
        reader.push(b"bcde");
        assert_eq!(reader.next().unwrap().unwrap(), b"abcde");
    }
}
