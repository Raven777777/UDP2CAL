#!/usr/bin/env python3
"""Measure VB-Cable Input -> Output loopback latency.

Plays a 300-6000 Hz chirp into the VB-Cable playback endpoint while capturing
the VB-Cable capture endpoint, then correlates the capture against the chirp
and converts sample offsets to times using PortAudio callback timestamps.

Requires: numpy, sounddevice (pip install -r requirements.txt)
"""

import argparse
import sys
import time

import numpy as np
import sounddevice as sd

SR = 48000
CHIRP_DUR = 0.05
CHIRP_PRE = 0.5
STREAM_DUR = 1.2


def make_chirp(sr, dur=CHIRP_DUR, f0=300.0, f1=6000.0, amp=0.5):
    t = np.arange(int(dur * sr)) / sr
    phase = 2.0 * np.pi * (f0 * t + (f1 - f0) / (2.0 * dur) * t * t)
    return (amp * np.sin(phase)).astype(np.float32)


def locate_chirp(rec, chirp):
    """Return (sample_index, confidence) of the chirp inside rec."""
    ref = chirp / (np.max(np.abs(chirp)) + 1e-9)
    n = 1 << int(np.ceil(np.log2(len(rec) + len(ref))))
    corr = np.fft.irfft(np.fft.rfft(rec, n) * np.conj(np.fft.rfft(ref, n)), n)
    pk = int(np.argmax(corr[:len(rec)]))
    conf = float(corr[pk] / (np.median(np.abs(corr)) + 1e-9))
    return pk, conf


def time_of_output_sample(out_chunks, sample_index, sr):
    """PortAudio DAC time of a given output sample index."""
    for start, frames, dac_time in out_chunks:
        if start <= sample_index < start + frames:
            return dac_time + (sample_index - start) / sr
    return None


def time_of_input_sample(in_chunks, sample_index, sr):
    """PortAudio ADC time of a given captured sample index."""
    offset = 0
    for chunk, adc_time in in_chunks:
        if offset <= sample_index < offset + len(chunk):
            return adc_time + (sample_index - offset) / sr
        offset += len(chunk)
    return None


def detect_devices():
    """Find WASAPI VB-Cable input/output endpoints by name."""
    api_index = None
    for idx, api in enumerate(sd.query_hostapis()):
        if "wasapi" in api["name"].lower():
            api_index = idx
            break
    if api_index is None:
        raise RuntimeError("Windows WASAPI host API not found")
    input_dev = output_dev = None
    for idx, dev in enumerate(sd.query_devices()):
        if dev["hostapi"] != api_index:
            continue
        name = dev["name"].lower()
        if "cable input" in name and dev["max_output_channels"] > 0 and output_dev is None:
            output_dev = idx
        elif "cable output" in name and dev["max_input_channels"] > 0 and input_dev is None:
            input_dev = idx
    if input_dev is None or output_dev is None:
        raise RuntimeError(
            "VB-Cable WASAPI endpoints not found (need 'CABLE Input' playback and 'CABLE Output' recording); "
            "install VB-Cable or pass --input/--output"
        )
    return input_dev, output_dev


def measure_once(in_dev, out_dev, sr=SR, latency="low", blocksize=0,
                 exclusive=False, dtype="float32", n_ch=2, host_ks=False):
    chirp = make_chirp(sr)
    pre = int(CHIRP_PRE * sr)
    out = np.zeros(int(STREAM_DUR * sr), np.float32)
    out[pre:pre + len(chirp)] = chirp
    out_st = np.repeat(out[:, None], n_ch, axis=1)

    out_chunks = []
    in_chunks = []
    pos = [0]

    def out_cb(outdata, frames, time_info, status):
        start = pos[0]
        outdata[:] = out_st[start:start + frames] if start < len(out_st) else 0
        out_chunks.append((start, frames, time_info.outputBufferDacTime))
        pos[0] = start + frames

    def in_cb(indata, frames, time_info, status):
        in_chunks.append((indata.copy(), time_info.inputBufferAdcTime))

    kwargs = dict(samplerate=sr, dtype=dtype, latency=latency,
                  blocksize=blocksize, channels=n_ch)
    if host_ks:
        extra = None
    elif exclusive:
        extra = sd.WasapiSettings(exclusive=True)
    else:
        extra = None
    out_stream = sd.OutputStream(device=out_dev, callback=out_cb, extra_settings=extra, **kwargs)
    in_stream = sd.InputStream(device=in_dev, callback=in_cb, extra_settings=extra, **kwargs)
    with out_stream, in_stream:
        time.sleep(STREAM_DUR + 0.3)

    rec = np.concatenate([chunk for chunk, _ in in_chunks])[:, 0]
    if np.max(np.abs(rec)) < 1e-3:
        return None
    pk, conf = locate_chirp(rec, chirp)
    adc_time = time_of_input_sample(in_chunks, pk, sr)
    dac_time = time_of_output_sample(out_chunks, pre, sr)
    if adc_time is None or dac_time is None:
        return None
    return (adc_time - dac_time) * 1000.0, pk, conf


def run_mode(label, in_dev, out_dev, sr, runs, **kwargs):
    values = []
    for _ in range(runs):
        try:
            result = measure_once(in_dev, out_dev, sr=sr, **kwargs)
        except Exception as exc:  # unsupported mode / device busy
            print("%s: FAIL %s" % (label, str(exc).splitlines()[0][:200]))
            return values
        if result is None:
            print("%s: silent (no chirp captured)" % label)
            continue
        ms, pk, conf = result
        values.append(ms)
        print("%s: %.2f ms (%.0f smp), peak_smp=%d conf=%.1f" % (label, ms, ms * sr / 1000.0, pk, conf))
    if values:
        print("%s summary: n=%d min=%.2f avg=%.2f max=%.2f ms"
              % (label, len(values), min(values), sum(values) / len(values), max(values)))
    return values


def selftest():
    """Validate correlation and timestamp mapping on synthetic data."""
    sr = SR
    chirp = make_chirp(sr)
    rng = np.random.default_rng(1234)
    delay_smp = 137
    lead = int(0.2 * sr)
    rec = np.zeros(lead + 8000, np.float32)
    rec[lead + delay_smp:lead + delay_smp + len(chirp)] = chirp
    rec += (rng.standard_normal(len(rec)) * 1e-5).astype(np.float32)
    pk, conf = locate_chirp(rec, chirp)
    assert abs(pk - (lead + delay_smp)) <= 1, (pk, lead + delay_smp)
    assert conf > 100, conf

    # timestamp mapping: chunk list -> sample time
    in_chunks = [(rec[:1000, None], 10.0), (rec[1000:2000, None], 10.0 + 1000 / sr)]
    t = time_of_input_sample(in_chunks, 1500, sr)
    assert abs(t - (10.0 + 1500 / sr)) < 1e-9, t
    out_chunks = [(0, 480, 5.0), (480, 480, 5.0 + 480 / sr)]
    t = time_of_output_sample(out_chunks, 600, sr)
    assert abs(t - (5.0 + 600 / sr)) < 1e-9, t
    assert time_of_input_sample(in_chunks, 9999, sr) is None
    print("selftest: OK (pk=%d conf=%.0f)" % (pk, conf))
    return 0


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--mode", choices=("shared", "excl", "ks", "all"), default="shared")
    parser.add_argument("--runs", type=int, default=1)
    parser.add_argument("--sample-rate", type=int, default=SR)
    parser.add_argument("--input", type=int, default=None, help="input device index (CABLE Output)")
    parser.add_argument("--output", type=int, default=None, help="output device index (CABLE Input)")
    parser.add_argument("--selftest", action="store_true", help="run offline self-check without audio devices")
    args = parser.parse_args(argv)

    if args.selftest:
        return selftest()
    if args.runs < 1:
        print("--runs must be >= 1", file=sys.stderr)
        return 2

    if args.input is None or args.output is None:
        try:
            auto_in, auto_out = detect_devices()
        except RuntimeError as exc:
            print(str(exc), file=sys.stderr)
            return 1
        in_dev = args.input if args.input is not None else auto_in
        out_dev = args.output if args.output is not None else auto_out
    else:
        in_dev, out_dev = args.input, args.output

    print("devices: input=%d output=%d sr=%d runs=%d" % (in_dev, out_dev, args.sample_rate, args.runs))
    if args.mode in ("shared", "all"):
        run_mode("WASAPI-shared low auto", in_dev, out_dev, args.sample_rate, args.runs, latency="low")
        run_mode("WASAPI-shared low blk480", in_dev, out_dev, args.sample_rate, args.runs, latency="low", blocksize=480)
        run_mode("WASAPI-shared default", in_dev, out_dev, args.sample_rate, args.runs, latency="high")
    if args.mode in ("excl", "all"):
        for dtype in ("int16", "float32"):
            run_mode("WASAPI-excl %s auto" % dtype, in_dev, out_dev, args.sample_rate, args.runs,
                     latency="low", exclusive=True, dtype=dtype)
            run_mode("WASAPI-excl %s blk128" % dtype, in_dev, out_dev, args.sample_rate, args.runs,
                     latency="low", exclusive=True, dtype=dtype, blocksize=128)
    if args.mode in ("ks", "all"):
        run_mode("WDM-KS low", in_dev, out_dev, args.sample_rate, args.runs, latency="low", host_ks=True)
        run_mode("WDM-KS blk128", in_dev, out_dev, args.sample_rate, args.runs,
                 latency="low", host_ks=True, blocksize=128)
    return 0


if __name__ == "__main__":
    sys.exit(main())
