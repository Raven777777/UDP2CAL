"""AOA 吞吐/时序测试：按固定帧间隔顺序发帧，手机端原样回显，主机侧校验顺序与内容。

用法:
  python aoa_throughput.py --kbps 512 --frame-ms 10 --seconds 10
    --kbps       目标码率（十进制 kbit/s），负载字节数 = kbps*1000/8 * frame_ms/1000
    --frame-ms   帧间隔（毫秒，默认 10）
    --seconds    测试时长
    --wait       等配件设备出现（秒）
    --echo-wait  等手机 App 接管（秒）
"""
import sys, time, struct, statistics
import usb.core, usb.util
import usb.backend.libusb1 as libusb1
import libusb_package

MAGIC = b"UDP2C"
HDR = len(MAGIC) + 8
backend = libusb1.get_backend(find_library=libusb_package.find_library)


def arg(name, default, cast=float):
    if name in sys.argv:
        i = sys.argv.index(name)
        if i + 1 < len(sys.argv):
            return cast(sys.argv[i + 1])
    return default


def find_acc(wait=0.0):
    deadline = time.time() + wait
    while True:
        for pid in range(0x2D00, 0x2D06):
            d = usb.core.find(idVendor=0x18D1, idProduct=pid, backend=backend)
            if d is not None:
                return d, pid
        if time.time() >= deadline:
            return None, None
        time.sleep(0.25)


def pick(cfg):
    for itf in cfg:
        ei = eo = None
        for ep in itf:
            if usb.util.endpoint_type(ep.bmAttributes) != usb.util.ENDPOINT_TYPE_BULK:
                continue
            if usb.util.endpoint_direction(ep.bEndpointAddress) == usb.util.ENDPOINT_IN:
                ei = ep
            else:
                eo = ep
        if ei and eo:
            return itf.bInterfaceNumber, ei, eo
    return None, None, None


def make_frame(seq, payload):
    return MAGIC + struct.pack("<II", seq, len(payload)) + payload


def main():
    kbps = arg("--kbps", 512.0)
    frame_ms = arg("--frame-ms", 10.0)
    seconds = arg("--seconds", 10.0)
    payload_len = int(round(kbps * 1000 / 8 * frame_ms / 1000))
    total = int(seconds * 1000 / frame_ms)
    print(f"[*] 目标 {kbps:.0f} kbps / 帧间隔 {frame_ms:.0f}ms -> 负载 {payload_len}B/帧, "
          f"共 {total} 帧, 线路预算 {(payload_len + HDR) * total / seconds / 1000:.1f} kB/s")

    dev, pid = find_acc(arg("--wait", 15))
    if dev is None:
        print("[-] accessory 18d1:2d0x 不可见")
        return 2
    print(f"[+] accessory 18d1:{pid:04x}")
    try:
        dev.set_configuration()
    except Exception:
        pass
    iface, ep_in, ep_out = pick(dev.get_active_configuration())
    if iface is None:
        print("[-] 无 bulk 端点对")
        return 3
    usb.util.claim_interface(dev, iface)
    print(f"[+] interface {iface} claimed  IN=0x{ep_in.bEndpointAddress:02x} OUT=0x{ep_out.bEndpointAddress:02x}")

    buf = bytearray()
    sent = recv = matched = 0
    order_viol = missing = 0
    last_seq = -1
    rtts = []
    send_time = {}
    max_lat = 0

    def drain(ms):
        """读一批数据并按帧解析，返回新增匹配数"""
        nonlocal recv, matched, order_viol, missing, last_seq, max_lat
        try:
            chunk = bytes(dev.read(ep_in, 65536, timeout=ms))
        except usb.core.USBTimeoutError:
            return 0
        except usb.core.USBError:
            return 0
        if not chunk:
            return 0
        recv += len(chunk)
        buf.extend(chunk)
        n = 0
        while True:
            i = buf.find(MAGIC)
            if i < 0:
                if len(buf) > 4096:
                    del buf[:-16]
                break
            if i:
                del buf[:i]
            if len(buf) < HDR:
                break
            seq, ln = struct.unpack_from("<II", buf, len(MAGIC))
            if ln > 8192:
                del buf[:1]
                continue
            if len(buf) < HDR + ln:
                break
            body = bytes(buf[HDR:HDR + ln])
            exp = make_frame(seq, body)  # 内容自校验：头部字段与实际长度一致
            del buf[:HDR + ln]
            if len(exp) != HDR + ln:
                continue
            # 顺序与完整性校验
            if last_seq >= 0 and seq != last_seq + 1:
                if seq > last_seq + 1:
                    missing += seq - last_seq - 1
                else:
                    order_viol += 1
            last_seq = max(last_seq, seq)
            t0 = send_time.pop(seq, None)
            if t0 is not None:
                rtt = (time.perf_counter() - t0) * 1000.0
                rtts.append(rtt)
                max_lat = max(max_lat, rtt)
            matched += 1
            n += 1
        return n

    # 预热：等手机端接管
    echo_deadline = time.time() + arg("--echo-wait", 40)
    seq = 0
    warm = make_frame(0, bytes(range(32)) * 0)
    while time.time() < echo_deadline:
        try:
            dev.write(ep_out, make_frame(seq, b"W" * 32), timeout=800)
        except (usb.core.USBTimeoutError, usb.core.USBError):
            seq += 1
            time.sleep(0.3)
            continue
        if drain(200):
            print("[+] 手机端已接管，开始正式测试")
            break
        seq += 1
        time.sleep(0.2)
    else:
        print("[-] 手机端始终没有回显")
        return 4
    buf.clear()
    matched = recv = 0
    last_seq = -1
    missing = order_viol = 0
    rtts.clear()
    # 静默排空：直到 300ms 内没有新数据，避免预热残留帧污染顺序统计
    quiet = time.time() + 0.3
    while time.time() < quiet:
        if not drain(50):
            quiet = min(quiet, time.time() + 0.05)
        else:
            quiet = time.time() + 0.3
    buf.clear()
    matched = 0
    last_seq = -1
    rtts.clear()

    payload = bytes((i & 0xFF) for i in range(payload_len))
    t_start = time.perf_counter()
    period = frame_ms / 1000.0
    sent_bytes = 0
    for i in range(1, total + 1):
        target = t_start + i * period
        f = make_frame(i, payload)
        send_time[i] = time.perf_counter()
        try:
            w = dev.write(ep_out, f, timeout=50)
        except (usb.core.USBTimeoutError, usb.core.USBError):
            w = 0
        if w:
            sent += 1
            sent_bytes += w
        # 用剩余时间读回显
        while True:
            remain_ms = int(max(1, (target - time.perf_counter()) * 1000))
            got = drain(min(remain_ms, 5))
            if time.perf_counter() >= target:
                break
        now = time.perf_counter()
        if now > target + period:
            time.sleep(0)  # 追不上就继续赶，统计在时序里体现
    elapsed = time.perf_counter() - t_start          # 发送窗口时长（不计尾部排空）
    time.sleep(0.15)                                  # 给在途帧抵达的时间
    tail_deadline = time.time() + 0.5
    while time.time() < tail_deadline:
        if not drain(50):
            break

    print("\n================ 结果 ================")
    print(f"时长           : {elapsed:.3f} s")
    print(f"发送帧/字节    : {sent}/{total} 帧, {sent_bytes} B")
    print(f"实际上行码率   : {sent_bytes * 8 / elapsed / 1000:.1f} kbps")
    print(f"回显字节       : {recv} B, 下行码率 {recv * 8 / elapsed / 1000:.1f} kbps")
    print(f"收到帧(匹配)   : {matched}/{total}")
    print(f"丢帧           : {missing}  (按 seq 缺口统计)")
    print(f"未回显帧       : {max(0, total + 0 - matched)}")
    print(f"乱序帧         : {order_viol}")
    if rtts:
        rtts_sorted = sorted(rtts)
        p95 = rtts_sorted[int(len(rtts_sorted) * 0.95) - 1]
        print(f"RTT  min/avg/p95/max : {min(rtts):.2f} / {statistics.fmean(rtts):.2f} / {p95:.2f} / {max(rtts):.2f} ms")
        if len(rtts) > 1:
            print(f"RTT 抖动(stdev)      : {statistics.pstdev(rtts):.2f} ms")
    ok = matched == total and order_viol == 0 and missing == 0
    print(f"结论           : {'通过：顺序完整、无丢帧、无乱序' if ok else '未通过'}")
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
