"""Minimal AOA (Android Open Accessory) probe. Read-only unless --start is given."""
import sys
import usb.core
import usb.backend.libusb1 as libusb1
import libusb_package

GET_PROTOCOL, SEND_STRING, START = 51, 52, 53
AOA_VID = 0x18D1                            # accessory mode re-enumerates as 18d1:2d00..2d05
ANCHORS = {                                 # known Android vendor ids (normal mode)
    0x18D1: "Google/AOA", 0x2D95: "vivo/iQOO", 0x04E8: "Samsung", 0x22B8: "Motorola",
    0x2717: "Xiaomi", 0x12D1: "Huawei", 0x0BB4: "HTC", 0x05C6: "Qualcomm",
    0x1004: "LG", 0x2A70: "OnePlus", 0x2916: "OnePlus", 0x0FCE: "Sony",
}
STRINGS = ["UDP2CAL", "UDP2CAL-AOA-Test", "AOA link probe", "1.0", "https://localhost/", "0001"]

backend = libusb1.get_backend(find_library=libusb_package.find_library)


def names(d):
    try:
        return f"{d.manufacturer or '?'} / {d.product or '?'}"
    except Exception as e:
        return f"(strings unavailable: {type(e).__name__}: {e})"


def dump_all():
    devs = list(usb.core.find(find_all=True, backend=backend) or [])
    print(f"[*] libusb backend OK, {len(devs)} device(s) visible:")
    for d in devs:
        print(f"    {d.idVendor:04x}:{d.idProduct:04x}  {names(d)}")
    return devs


def try_get_protocol(dev):
    try:
        dev.set_configuration()
    except Exception as e:
        print(f"    (set_configuration ignored: {e})")
    try:
        ret = dev.ctrl_transfer(0xC0, GET_PROTOCOL, 0, 0, 2, timeout=2000)
        ver = int.from_bytes(bytes(ret), "little")
        print(f"[+] GET_PROTOCOL -> {ver} (AOA{1 if ver == 1 else 2} supported)")
        return ver
    except Exception as e:
        print(f"[-] GET_PROTOCOL failed: {type(e).__name__}: {e}")
        return 0


def send_aoa(dev):
    for i, s in enumerate(STRINGS):
        try:
            n = dev.ctrl_transfer(0x40, SEND_STRING, 0, i, (s + "\0").encode(), timeout=2000)
            print(f"[+] SEND_STRING[{i}] '{s}' -> {n}")
        except Exception as e:
            print(f"[-] SEND_STRING[{i}] failed: {e}")
            return False
    try:
        dev.ctrl_transfer(0x40, START, 0, 0, None, timeout=2000)
        print("[+] START sent -> phone should re-enumerate as 18d1:2d0x and prompt the accessory App.")
        return True
    except Exception as e:
        print(f"[-] START failed: {e}")
        return False


def main():
    print(f"[*] dll: {libusb_package.get_library_path()}")
    devs = dump_all()
    cand = [d for d in devs if d.idVendor in ANCHORS]
    if not cand:
        print("[-] No Android device visible to libusb.")
        print("    Windows: the phone is bound to wpdmtp.inf (MTP), libusb/WinUSB cannot open it.")
        return 3
    for d in cand:
        print(f"[*] candidate {d.idVendor:04x}:{d.idProduct:04x} ({ANCHORS.get(d.idVendor, '?')})")
        ver = try_get_protocol(d)
        if ver and "--start" in sys.argv:
            send_aoa(d)
        elif ver:
            print("[i] handshake not triggered; re-run with --start to actually switch to AOA mode.")
    return 0


if __name__ == "__main__":
    sys.exit(main())
