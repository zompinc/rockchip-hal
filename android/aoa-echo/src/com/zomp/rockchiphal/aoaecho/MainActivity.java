package com.zomp.rockchiphal.aoaecho;

import android.app.Activity;
import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import android.content.IntentFilter;
import android.hardware.usb.UsbAccessory;
import android.hardware.usb.UsbManager;
import android.os.Build;
import android.os.Bundle;
import android.os.ParcelFileDescriptor;
import android.util.Log;
import android.widget.ScrollView;
import android.widget.TextView;
import java.io.FileInputStream;
import java.io.FileOutputStream;
import java.io.IOException;
import java.nio.charset.StandardCharsets;

/**
 * Opens the rockchip-hal board as a USB accessory and writes back what it
 * reads, prefixed with "echo: ". Logs each step under the tag AoaEcho, so a
 * test can follow it with adb logcat. Closes the accessory as soon as it
 * goes: while the app holds it open, Android ignores the board's next
 * request to start accessory mode.
 */
public class MainActivity extends Activity {
  private static final String TAG = "AoaEcho";

  private TextView log;
  private ParcelFileDescriptor descriptor;
  private Thread worker;
  private final BroadcastReceiver detached =
      new BroadcastReceiver() {
        @Override
        public void onReceive(Context context, Intent intent) {
          say("detached");
          close();
        }
      };

  @Override
  protected void onCreate(Bundle state) {
    super.onCreate(state);
    log = new TextView(this);
    ScrollView scroll = new ScrollView(this);
    scroll.addView(log);
    setContentView(scroll);
    say("waiting for the board");
    registerReceiver(
        detached,
        new IntentFilter(UsbManager.ACTION_USB_ACCESSORY_DETACHED),
        Context.RECEIVER_EXPORTED);
    open(getIntent());
  }

  @Override
  protected void onNewIntent(Intent intent) {
    super.onNewIntent(intent);
    open(intent);
  }

  @Override
  protected void onDestroy() {
    unregisterReceiver(detached);
    close();
    super.onDestroy();
  }

  private synchronized void open(Intent intent) {
    UsbManager manager = getSystemService(UsbManager.class);
    UsbAccessory accessory = accessoryOf(intent);
    if (accessory == null) {
      UsbAccessory[] list = manager.getAccessoryList();
      accessory = list == null || list.length == 0 ? null : list[0];
    }
    if (accessory == null) {
      return;
    }
    if (!manager.hasPermission(accessory)) {
      say("no permission for " + accessory);
      return;
    }
    close();
    descriptor = manager.openAccessory(accessory);
    if (descriptor == null) {
      say("could not open " + accessory.getModel());
      return;
    }
    say("opened " + accessory.getManufacturer() + " " + accessory.getModel() + " " + accessory.getVersion());
    final ParcelFileDescriptor fd = descriptor;
    worker = new Thread(() -> echo(fd), "aoa-echo");
    worker.start();
  }

  // The typed getParcelableExtra is API 33; the app runs from API 26.
  @SuppressWarnings("deprecation")
  private static UsbAccessory accessoryOf(Intent intent) {
    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
      return intent.getParcelableExtra(UsbManager.EXTRA_ACCESSORY, UsbAccessory.class);
    }
    return intent.getParcelableExtra(UsbManager.EXTRA_ACCESSORY);
  }

  private void echo(ParcelFileDescriptor fd) {
    // The accessory driver wants reads of at least 16 KiB.
    byte[] buffer = new byte[16384];
    try (FileInputStream in = new FileInputStream(fd.getFileDescriptor());
        FileOutputStream out = new FileOutputStream(fd.getFileDescriptor())) {
      while (true) {
        int n = in.read(buffer);
        if (n < 0) {
          break;
        }
        String text = new String(buffer, 0, n, StandardCharsets.UTF_8);
        say("got " + n + " bytes: " + text.trim());
        out.write(("echo: " + text).getBytes(StandardCharsets.UTF_8));
        out.flush();
      }
    } catch (IOException e) {
      say("closed: " + e.getMessage());
    }
    synchronized (this) {
      if (descriptor == fd) {
        close();
      }
    }
  }

  private synchronized void close() {
    if (descriptor != null) {
      try {
        descriptor.close();
      } catch (IOException e) {
        Log.w(TAG, "close", e);
      }
      descriptor = null;
    }
  }

  private void say(String line) {
    Log.i(TAG, line);
    runOnUiThread(() -> log.append(line + "\n"));
  }
}
