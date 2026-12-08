"""AOA bulk link test: accessory(18d1:2d0x) 上做 Bulk 双向回显校验。

用法:
  python aoa_link.py --wait 20 --echo-wait 90
    --wait       等配件设备出现（秒）
    --echo-wait  等手机 App 接管并回显的总窗口（秒）；期间请在手机上点“允许”
"""
import sys, time, struct
import usb.core, usb.util
import usb.backend.libusb1 as libusb1
import libusb_package

AOA_PIDS = range(0x2D00, 0x2D06)
MAGIC = b"UDP2C"
backend = libusb1.get_backend(find_library=libusb_package.find_library)


def arg(name, default):
    if name in sys.argv:
        i = sys.argv.index(name)
        if i + 1 < len(sys.argv):
            return float(sys.argv[i + 1])
    return default


def find_acc(wait=0.0):
    deadline = time.time() + wait
    while True:
        for pid in AOA_PIDS:
            d = usb.core.find(idVendor=0x18D1, idProduct=pid, backend=backend)
            if d is not None:
                return d, pid
        if time.time() >= deadline:
            return None, None
        time.sleep(0.25)


def pick_endpoints(cfg):
    for itf in cfg:
        i_in = i_out = None
        for ep in itf:
            if usb.util.endpoint_type(ep.bmAttributes) != usb.util.ENDPOINT_TYPE_BULK:
                continue
            if usb.util.endpoint_direction(ep.bEndpointAddress) == usb.util.ENDPOINT_IN:
                i_in = ep
            else:
                i_out = ep
        if i_in and i_out:
            return itf.bInterfaceNumber, i_in, i_out
    return None, None, None


def frame(seq):
    return MAGIC + struct.pack("<II", seq, 8) + b"AOA-PING"


def main():
    dev, pid = find_acc(arg("--wait", 20))
    if dev is None:
        print("[-] accessory 18d1:2d0x NOT visible to libusb")
        return 2
    print(f"[+] accessory 18d1:{pid:04x}")
    try:
        dev.set_configuration()
    except Exception as e:
        print(f"    (set_configuration: {e})")
    iface_no, ep_in, ep_out = pick_endpoints(dev.get_active_configuration())
    if iface_no is None:
        print("[-] no bulk endpoint pair")
        return 3
    print(f"[+] interface {iface_no}: bulk IN=0x{ep_in.bEndpointAddress:02x}({ep_in.wMaxPacketSize}B) "
          f"OUT=0x{ep_out.bEndpointAddress:02x}({ep_out.wMaxPacketSize}B)")
    usb.util.claim_interface(dev, iface_no)
    print(f"[+] claimed interface {iface_no}")

    echo_wait = arg("--echo-wait", 90)
    deadline = time.time() + echo_wait
    got_echo = False
    seq = 0
    try:
        # 阶段 1：反复发送，直到收到任何一个回显（等手机 App 打开配件 FD / 用户点允许）
        while time.time() < deadline:
            seq += 1
            payload = frame(seq)
            try:
                dev.write(ep_out, payload, timeout=1500)
            except usb.core.USBTimeoutError:
                if seq % 10 == 0:
                    print(f"    seq={seq} OUT 端点 NAK（手机端还没有读配件 FD）", flush=True)
                time.sleep(0.4)
                continue
            except usb.core.USBError as e:
                # EPIPE: 端点被 stall/halt，清掉再退避重试
                try:
                    usb.util.clear_halt(ep_out)
                    usb.util.clear_halt(ep_in)
                except Exception:
                    pass
                print(f"    seq={seq} OUT 端点错误 {e} -> 已清 halt，退避 1s", flush=True)
                time.sleep(1.0)
                continue
            try:
                rx = bytes(dev.read(ep_in, 4096, timeout=1000))
                print(f"[<] 首次收到回显 {len(rx)}B: {rx.hex()}", flush=True)
                got_echo = True
                break
            except usb.core.USBTimeoutError:
                print(f"    seq={seq} 已发 {len(payload)}B，暂无回显（等手机端接管/点允许）", flush=True)
        if not got_echo:
            print(f"[-] {echo_wait:.0f}s 内没有任何回显：手机端 App 没有接管配件")
            return 4

        # 阶段 2：排空积压，再做严格的逐帧校验
        time.sleep(0.3)
        while True:
            try:
                dev.read(ep_in, 4096, timeout=300)
            except usb.core.USBTimeoutError:
                break
        ok = 0
        for i in range(1, 6):
            payload = frame(1000 + i)
            dev.write(ep_out, payload, timeout=2000)
            for _ in range(20):
                try:
                    rx = bytes(dev.read(ep_in, 4096, timeout=500))
                except usb.core.USBTimeoutError:
                    continue
                if rx == payload:
                    print(f"[✓] seq={1000+i} 回显完全一致 ({len(rx)}B) {rx.hex()}")
                    ok += 1
                    break
                print(f"    seq={1000+i} 收到非匹配数据 {len(rx)}B: {rx.hex()}")
            else:
                print(f"[x] seq={1000+i} 未收到匹配回显")
        print(f"\n[*] 结果: 严格回显匹配 {ok}/5")
        return 0 if ok == 5 else 1
    finally:
        usb.util.dispose_resources(dev)


if __name__ == "__main__":
    sys.exit(main())
