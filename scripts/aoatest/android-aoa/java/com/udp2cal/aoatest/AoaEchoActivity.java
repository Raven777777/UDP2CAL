package com.udp2cal.aoatest;

import android.app.Activity;
import android.app.PendingIntent;
import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import android.content.IntentFilter;
import android.hardware.usb.UsbAccessory;
import android.hardware.usb.UsbManager;
import android.os.Bundle;
import android.os.ParcelFileDescriptor;
import android.util.Log;
import android.view.WindowManager;
import android.widget.ScrollView;
import android.widget.TextView;

import java.io.FileInputStream;
import java.io.FileOutputStream;
import java.util.Locale;

/**
 * 最小 AOA 配件端：轮询等配件 -> 申请权限 -> 打开 FD -> 把收到的字节原样回显。
 * 仅用于主机侧双向字节流连通性测试，不参与 UDP2CAL 业务。
 */
public class AoaEchoActivity extends Activity {
    private static final String TAG = "AOAECHO";
    private static final String ACTION_USB_PERMISSION = "com.udp2cal.aoatest.USB_PERMISSION";

    private UsbManager usbManager;
    private volatile ParcelFileDescriptor pfd;
    private volatile boolean running;
    private volatile boolean permissionRequested;
    private Thread supervisor, echoThread;
    private TextView status;
    private long rxBytes, txBytes;
    private int frames;
    private String lastNotice = "";

    private final BroadcastReceiver permReceiver = new BroadcastReceiver() {
        @Override public void onReceive(Context context, Intent intent) {
            if (ACTION_USB_PERMISSION.equals(intent.getAction())) {
                boolean granted = intent.getBooleanExtra(UsbManager.EXTRA_PERMISSION_GRANTED, false);
                log("permission broadcast: " + (granted ? "GRANTED" : "DENIED"));
                permissionRequested = false;
                if (!granted) log("请在弹窗点“允许”，或到设置里给本应用 USB 权限");
            }
        }
    };

    @Override protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        getWindow().addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON);
        status = new TextView(this);
        status.setTextSize(13);
        status.setPadding(28, 28, 28, 28);
        // 不依赖主题：强制高对比配色，避免“白底白字”看起来像白屏
        status.setTextColor(0xFF000000);
        status.setBackgroundColor(0xFFFFFFFF);
        status.setText("AOA echo test booting ...");
        ScrollView sv = new ScrollView(this);
        sv.addView(status);
        setContentView(sv);
        usbManager = (UsbManager) getSystemService(Context.USB_SERVICE);
        try {
            registerReceiver(permReceiver, new IntentFilter(ACTION_USB_PERMISSION), Context.RECEIVER_EXPORTED);
        } catch (Exception e) {
            log("registerReceiver failed: " + e);
        }
        log("AOA echo test up / pid=" + android.os.Process.myPid());
        supervisor = new Thread(this::supervise, "aoa-supervisor");
        supervisor.start();
    }

    /** 主循环：等配件出现 -> 处理权限 -> 打开 -> 启回显线程 */
    private void supervise() {
        int emptyTicks = 0;
        while (!isFinishing()) {
            try {
                if (pfd == null) {
                    UsbAccessory[] list = usbManager.getAccessoryList();
                    if (list == null || list.length == 0) {
                        if (emptyTicks++ % 10 == 0) log("waiting for accessory (getAccessoryList empty) ...");
                        Thread.sleep(500);
                        continue;
                    }
                    emptyTicks = 0;
                    UsbAccessory acc = list[0];
                    if (!permissionRequested && !usbManager.hasPermission(acc)) {
                        log(String.format(Locale.US, "requesting permission for mfr=%s model=%s",
                                acc.getManufacturer(), acc.getModel()));
                        permissionRequested = true;
                        Intent i = new Intent(ACTION_USB_PERMISSION).setPackage(getPackageName());
                        PendingIntent pi = PendingIntent.getBroadcast(this, 0, i,
                                PendingIntent.FLAG_MUTABLE | PendingIntent.FLAG_UPDATE_CURRENT);
                        usbManager.requestPermission(acc, pi);
                    } else if (usbManager.hasPermission(acc)) {
                        ParcelFileDescriptor p = usbManager.openAccessory(acc);
                        if (p == null) {
                            log("openAccessory() -> null, retry in 1s");
                            Thread.sleep(1000);
                        } else {
                            pfd = p;
                            log("openAccessory OK, fd=" + pfd.getFd());
                            running = true;
                            echoThread = new Thread(this::echoLoop, "aoa-echo");
                            echoThread.start();
                        }
                    }
                }
                Thread.sleep(300);
            } catch (Exception e) {
                log("supervisor: " + e);
                try { Thread.sleep(500); } catch (InterruptedException ignored) { }
            }
        }
    }

    private void echoLoop() {
        byte[] buf = new byte[16384];
        try (FileInputStream in = new FileInputStream(pfd.getFileDescriptor());
             FileOutputStream out = new FileOutputStream(pfd.getFileDescriptor())) {
            while (running) {
                int n = in.read(buf);
                if (n <= 0) continue;
                rxBytes += n;
                frames++;
                out.write(buf, 0, n);
                out.flush();
                txBytes += n;
                final String line = "echo rx=" + rxBytes + " tx=" + txBytes + " frames=" + frames + " last=" + n + "B";
                Log.i(TAG, line);
                runOnUiThread(() -> log(line));
            }
        } catch (Exception e) {
            log("echo loop ended: " + e);
        } finally {
            // 关键：配件断开后必须把 pfd 置空，否则 supervisor 会一直以为还连着、不再重连
            running = false;
            ParcelFileDescriptor old = pfd;
            pfd = null;
            try { if (old != null) old.close(); } catch (Exception ignored) { }
            log("accessory released, waiting for next attach ...");
        }
    }

    private void log(String s) {
        Log.i(TAG, s);
        if (status == null) return;
        runOnUiThread(() -> {
            status.append(s + "\n");
            if (status.getText().length() > 4000) status.setText(s + "\n");
        });
    }

    @Override protected void onDestroy() {
        running = false;
        try { unregisterReceiver(permReceiver); } catch (Exception ignored) { }
        try { if (pfd != null) pfd.close(); } catch (Exception ignored) { }
        super.onDestroy();
    }
}
