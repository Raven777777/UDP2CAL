//! 分帧器微基准：650×100B 帧 / 64 KiB 批，重复 20000 次。
//! 旧实现 O(n²) `drain` + 每帧 `Vec` 分配；新实现游标借用零拷贝。
#[path = "../src/usb/frame.rs"]
#[allow(dead_code)]
mod frame;

use std::time::Instant;

fn main() {
    let rounds = 20_000usize;
    let frames = 650usize;
    let mut wire = Vec::with_capacity(frames * 102);
    for i in 0..frames {
        let payload = vec![(i & 0xFF) as u8; 100];
        assert!(frame::encode_into(&payload, &mut wire));
    }
    let t = Instant::now();
    let mut sum = 0usize;
    for _ in 0..rounds {
        let mut reader = frame::FrameReader::new();
        reader.push(&wire);
        while let Some(f) = reader.next() {
            sum += f.unwrap().len();
        }
    }
    let dt = t.elapsed();
    let bytes = (wire.len() * rounds) as f64;
    println!(
        "frames={frames} rounds={rounds} wall={dt:?} throughput={:.1} GiB/s sum={sum}",
        bytes / dt.as_secs_f64() / (1024.0 * 1024.0 * 1024.0)
    );
}
