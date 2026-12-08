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

/// 接收方向的分帧器：`push` 累积字节，`next` 借出一帧。
///
/// 性能约束（Bulk 一次读回 64 KiB 时约 650 帧/批）：
/// * `next` 用读游标前进，不搬移剩余字节——旧实现的 `drain(..n)` 在每帧后
///   搬移整个剩余缓冲，批内总拷贝是 O(帧数 × 批大小)，64 KiB 批实测比游标
///   慢 ~190 倍；
/// * 返回借用切片而不是 `Vec<u8>`，每帧零分配；调用方必须在同一轮循环内
///   消费完（本仓库的隧道/自测都满足）。
#[derive(Default)]
pub struct FrameReader {
    buf: Vec<u8>,
    /// 已消费前缀长度。只有 `push` 在需要腾空间时才压缩它。
    pos: usize,
}

impl FrameReader {
    pub fn new() -> Self {
        Self {
            buf: Vec::new(),
            pos: 0,
        }
    }

    pub fn push(&mut self, data: &[u8]) {
        if self.pos == self.buf.len() {
            // 上一批已全部消费：直接复用容量，避免缓冲无限增长
            self.buf.clear();
            self.pos = 0;
        } else if self.pos >= 4096 && self.pos * 2 >= self.buf.len() {
            // 已消费前缀足够大：压缩一次，防止“只读半帧”时容量只增不减。
            // 摊还 O(1)（每次压缩至少搬走 4 KiB 的已消费数据）。
            self.buf.copy_within(self.pos.., 0);
            self.buf.truncate(self.buf.len() - self.pos);
            self.pos = 0;
        }
        self.buf.extend_from_slice(data);
    }

    /// 当前未成帧的字节数（用于水位/诊断）
    pub fn pending(&self) -> usize {
        self.buf.len() - self.pos
    }

    /// 取出一帧；不足一帧返回 None。
    /// 长度前缀非法时返回 `Some(Err(..))` 并把缓冲清空——流已错位，继续解析
    /// 只会产生更多错误帧。
    pub fn next(&mut self) -> Option<Result<&[u8], String>> {
        let avail = self.buf.len() - self.pos;
        if avail < HEADER {
            return None;
        }
        let len = u16::from_le_bytes([self.buf[self.pos], self.buf[self.pos + 1]]) as usize;
        if !length_ok(len) {
            self.buf.clear();
            self.pos = 0;
            return Some(Err(format!("帧长度非法 ({len})，已丢弃 {avail} 字节缓冲")));
        }
        if avail < HEADER + len {
            return None;
        }
        let start = self.pos + HEADER;
        self.pos = start + len;
        Some(Ok(&self.buf[start..start + len]))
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
    fn large_batch_is_decoded_in_order_with_zero_leftover() {
        // 64 KiB / 100B 帧 ≈ 650 帧，正是 64 KiB Bulk 读的典型批量。
        let mut wire = Vec::new();
        for i in 0..650u16 {
            let payload = vec![(i & 0xFF) as u8; 100];
            assert!(encode_into(&payload, &mut wire));
        }
        let mut reader = FrameReader::new();
        reader.push(&wire);
        let mut seen = 0u16;
        while let Some(frame) = reader.next() {
            let body = frame.expect("批内帧必须合法");
            assert_eq!(body.len(), 100);
            assert_eq!(body[0], (seen & 0xFF) as u8);
            seen += 1;
        }
        assert_eq!(seen, 650);
        assert_eq!(reader.pending(), 0);
    }

    #[test]
    fn consumed_prefix_is_compacted_between_chunks() {
        let mut reader = FrameReader::new();
        let mut wire = Vec::new();
        encode_into(&vec![7u8; 5000], &mut wire);
        encode_into(&vec![8u8; 5000], &mut wire);
        reader.push(&wire);
        assert_eq!(reader.next().unwrap().unwrap().len(), 5000);
        // 再 push 一次会触发一次压缩；跨块帧仍必须正确
        encode_into(&vec![9u8; 10], &mut wire);
        reader.push(&wire[wire.len() - 12..]);
        assert_eq!(reader.next().unwrap().unwrap().len(), 5000);
        assert_eq!(reader.next().unwrap().unwrap().len(), 10);
        assert!(reader.next().is_none());
        assert_eq!(reader.pending(), 0);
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
