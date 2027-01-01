/*
 * usbkbd: makes a USB keyboard show up in SceHid, the Vita's own keyboard interface (psp2/hid.h), so that any program
 * that reads SceHid gets it. For PS TV, firmware 3.60 / 3.65.
 *
 * How: a USB driver claims devices with a boot-protocol keyboard, and hooks on three SceHid system calls add that
 * keyboard after whatever SceHid found itself (Bluetooth keyboards keep working).
 *
 * Nothing in the USB path touches any other device: storage is never claimed. Sony's "usb_charge" driver, which holds
 * HID devices, is unregistered first; the method is that of isage's tvikey and ViXEn (MIT), whose USB setup sequence
 * this follows. There is no unload: a reboot removes the plugin.
 */
#include <psp2kern/kernel/cpu.h>
#include <psp2kern/kernel/modulemgr.h>
#include <psp2kern/kernel/suspend.h>
#include <psp2kern/kernel/sysmem.h>
#include <psp2kern/kernel/syscon.h>
#include <psp2kern/kernel/sysroot.h>
#include <psp2kern/kernel/threadmgr.h>
#include <psp2kern/io/fcntl.h>
#include <psp2kern/io/stat.h>
#include <psp2kern/power.h>
#include <psp2kern/usbd.h>
#include <stdio.h>
#include <string.h>
#include <taihen.h>

#include "kbstate.h"
#include "media.h"


#define HANDLE 0x55534B42 /* "USKB": positive, as programs test handle > 0 */
#define MAX_REPORTS 16
#define VERSION 13 /* 1.3; see peek_hook */
#define STATUS_FILE "ur0:data/usbkbd_status.txt"
#define BOOT_FILE "ur0:data/usbkbd_starting.txt" /* see boot_ok */

/* ---- shared state: everything here is under `lock` ---- */
static SceKernelSpinlock lock;
static KbState state;
static int seen; /* a keyboard has been attached since the plugin started */

#define LOCKED(...)                                                          \
  do {                                                                       \
    SceKernelIntrStatus intr = ksceKernelSpinlockLowLockCpuSuspendIntr(&lock); \
    __VA_ARGS__;                                                             \
    ksceKernelSpinlockLowUnlockCpuResumeIntr(&lock, intr);                   \
  } while (0)

/* What happened, for the status file. Counts and codes only, never which keys. */
static volatile struct {
  int unregister_charge, register_driver, probes, attaches, detaches, attach_step, attach_error;
  int endpoint, attributes, interval;
  int set_config, set_protocol;
  int reads, reports, empty, last_count, read_errors, last_read_error;
  int lights, light_error;
} diag = {.set_config = 1, .set_protocol = 1}; /* 1: not done yet */

/* ---- who asks for keyboards, and when: the newest events, never keys ---- */
enum { F_ENUM, F_READ, F_PEEK, F_REG_ENUM, F_UNREG_ENUM, F_REG_READ, F_UNREG_READ, F_CLEAR,
       F_ALERT_ENUM, F_ALERT_READ, F_KEYS, F_ATTACH, F_DETACH, F_VOLUME };
static const char *const names[] = {"Enumerate",    "Read",         "Peek",  "RegEnumHint",   "UnregEnumHint",
                                    "RegReadHint",  "UnregReadHint", "Clear",
                                    "ALERT enum",   "ALERT read",   "(a key changed)", "(plugged in)", "(unplugged)", "(volume set)"};
typedef struct { uint32_t ms; int32_t pid; int fn, a, b, ret, times; char title[12]; } Event;
#define EVENTS 38
#define FIRST 14 /* the first events stay: the system signs up while it starts */
static Event events[EVENTS];
static unsigned event_count;

static unsigned slot(unsigned n) { return n < FIRST ? n : FIRST + (n - FIRST) % (EVENTS - FIRST); }

static void trace(int fn, int32_t pid, const char *title, int a, int b, int ret) {
  uint32_t ms = ksceKernelGetSystemTimeWide() / 1000;
  LOCKED({
    Event *e = event_count ? &events[slot(event_count - 1)] : NULL;
    if (e && e->fn == fn && e->pid == pid && e->a == a && e->b == b && e->ret == ret) {
      e->times++;
    } else {
      e = &events[slot(event_count++)];
      *e = (Event){.ms = ms, .pid = pid, .fn = fn, .a = a, .b = b, .ret = ret, .times = 1};
      if (title) memcpy(e->title, title, sizeof e->title);
    }
  });
}

static volatile int32_t probe_pid; /* Keyboard Probe reads all the time: not interesting */

static int record(int fn, int a, int b, int ret) {
  int32_t pid = ksceKernelGetProcessId();
  if (pid == probe_pid) return ret;
  char title[12] = {0};
  ksceKernelSysrootGetProcessTitleId(pid, title, sizeof title - 1);
  if (!strncmp(title, "KBPR", 4)) {
    probe_pid = pid;
    return ret;
  }
  trace(fn, pid, title, a, b, ret);
  return ret;
}

/* Programs (the on-screen keyboard, we hope) can register a callback that says "look for keyboards again" or "there is
 * something to read". SceHid does not know this keyboard, so the plugin has to call them for it. */
typedef struct { SceUID guid; int32_t pid; SceUID user; int read; } Hint;
#define HINTS 16
static Hint hints[HINTS];
static volatile int tell_enum, tell_read; /* set where callbacks can't be called; the worker does it */
static int hints_sent, hint_error;

static void hint_add(SceUID user, int read) {
  Hint h = {ksceKernelKernelUidForUserUid(ksceKernelGetProcessId(), user), ksceKernelGetProcessId(), user, read};
  if (h.guid <= 0) {
    hint_error = h.guid;
    return;
  }
  LOCKED(for (int i = 0; i < HINTS; i++) if (!hints[i].guid) {
    hints[i] = h;
    break;
  });
  if (!read && seen) tell_enum = 1; /* it came after the keyboard */
}

static void hint_remove(SceUID user, int read) {
  int32_t pid = ksceKernelGetProcessId();
  LOCKED(for (int i = 0; i < HINTS; i++)
    if (hints[i].guid && hints[i].pid == pid && hints[i].user == user && hints[i].read == read) hints[i].guid = 0);
}

static void hints_send(int read) {
  Hint h[HINTS];
  LOCKED(memcpy(h, hints, sizeof h));
  for (int i = 0; i < HINTS; i++) {
    if (!h[i].guid || h[i].read != read) continue;
    int r = ksceKernelNotifyCallback(h[i].guid, 0);
    trace(read ? F_ALERT_READ : F_ALERT_ENUM, h[i].pid, NULL, 0, 0, r);
    if (r >= 0) {
      hints_sent++;
      continue;
    }
    hint_error = r; /* its program is gone */
    LOCKED(if (hints[i].guid == h[i].guid) hints[i].guid = 0);
  }
}

/* ---- USB side ---- */
static struct {
  volatile int attached;
  int device, iface;
  SceUID in, control;
  int packet;
  int errors;              /* reads failed in a row */
  volatile int ready;      /* set up: the control pipe is free for the worker thread */
  volatile int busy;       /* a control transfer of the worker's is running */
  int lights_sent;
  /* the second interface, for the volume keys; any trouble with it leaves the typing alone */
  SceUID media_in;
  int media_iface, media_packet, media_size, media_errors;
  volatile int media_loaded; /* bytes of its description that have arrived; the worker reads it */
} dev;
static MediaMap media;
static volatile int media_held_now, media_pressed; /* MEDIA_... bits; pressed: not yet acted on */
static uint8_t media_buffer[64] __attribute__((aligned(64)));
static uint8_t media_description[512] __attribute__((aligned(64)));
static volatile struct { int interface, endpoint, size, result, found, reports, errors, set_result, volume, asked; } mdiag = {.interface = -1, .volume = -1};
static uint8_t in_buffer[64] __attribute__((aligned(64)));
static uint8_t light_buffer[64] __attribute__((aligned(64)));

/* ---- volume keys ----
 * Only collected here: the system's volume function is for user programs, and calling it from the plugin's own thread
 * crashed the console. usbkbd_volume.suprx, inside the system's shell, asks for the keys and sets the volume. */
static int volume_keys(void) {
  static uint64_t repeat_at;
  if (!dev.attached) return 0;
  uint64_t now = ksceKernelGetSystemTimeWide();
  int keys = __atomic_exchange_n(&media_pressed, 0, __ATOMIC_ACQ_REL), held = media_held_now & (MEDIA_UP | MEDIA_DOWN);
  if (keys) repeat_at = now + 400 * 1000;
  else if (held && now >= repeat_at) keys = held, repeat_at = now + 80 * 1000;
  return keys;
}

static int at_boot; /* loaded from the plugin list */
static volatile int reboot_asked; /* Ctrl + Alt + Delete; the worker does it */

static void read_next(void);

static void read_done(int32_t result, int32_t count, void *arg) {
  (void)arg;
  if (!dev.attached) return;
  if (result == 0) {
    diag.last_count = count;
    dev.errors = 0;
    if (count > 0) {
      uint8_t boot[8] = {0};
      memcpy(boot, in_buffer, count < 8 ? count : 8);
      uint64_t now = ksceKernelGetSystemTimeWide();
      int changed = 0;
      LOCKED(changed = kb_push(&state, boot, now));
      diag.reports++;
      if (changed) tell_read = 1;
      if (changed && kb_reboot_keys(&state)) reboot_asked = 1;
      if (changed) ksceKernelPowerTick(0); /* typing keeps the console awake; a repeated report must not */
    } else {
      diag.empty++;
    }
  } else {
    diag.read_errors++;
    diag.last_read_error = result;
    /* An unplugged keyboard can fail reads before its detach arrives: give up rather than spin. */
    if (++dev.errors > 20) return;
  }
  read_next();
}

static void read_next(void) {
  int r = ksceUsbdInterruptTransfer(dev.in, in_buffer, dev.packet, read_done, NULL);
  if (r < 0) diag.read_errors++, diag.last_read_error = r;
  else diag.reads++;
}

static void media_next(void);

static void media_done(int32_t result, int32_t count, void *arg) {
  (void)arg;
  if (!dev.attached) return;
  if (result == 0) {
    dev.media_errors = 0;
    int held = count > 0 ? media_held(&media, media_buffer, count) : -1;
    if (held >= 0) {
      mdiag.reports++;
      __atomic_fetch_or(&media_pressed, held & ~media_held_now, __ATOMIC_ACQ_REL);
      media_held_now = held;
      if (held) ksceKernelPowerTick(0);
    }
  } else {
    mdiag.errors++;
    if (++dev.media_errors > 20) return;
  }
  media_next();
}

static void media_next(void) {
  int r = ksceUsbdInterruptTransfer(dev.media_in, media_buffer, dev.media_packet, media_done, NULL);
  if (r < 0) mdiag.errors++, mdiag.result = r;
}

static void media_described(int32_t result, int32_t count, void *arg) {
  (void)arg;
  mdiag.result = result;
  if (!dev.attached) return;
  if (result == 0 && count > 0) dev.media_loaded = count;
  dev.ready = 1;
}

static void protocol_done(int32_t result, int32_t count, void *arg) {
  (void)count, (void)arg;
  diag.set_protocol = result; /* a refusal is not fatal: most keyboards send the boot layout anyway */
  if (!dev.attached) return;
  if (dev.media_in > 0) {
    /* GET_DESCRIPTOR, report descriptor */
    SceUsbdDeviceRequest rq = {.bmRequestType = 0x81, .bRequest = 6, .wValue = 0x2200, .wIndex = dev.media_iface, .wLength = dev.media_size};
    int r = ksceUsbdControlTransfer(dev.control, &rq, media_description, media_described, NULL);
    if (r >= 0) return;
    mdiag.result = r;
  }
  dev.ready = 1;
}

static void config_done(int32_t result, int32_t count, void *arg) {
  (void)count, (void)arg;
  diag.set_config = result;
  if (!dev.attached) return;
  /* SET_PROTOCOL 0: boot */
  SceUsbdDeviceRequest rq = {.bmRequestType = 0x21, .bRequest = 0x0B, .wIndex = dev.iface};
  int r = ksceUsbdControlTransfer(dev.control, &rq, NULL, protocol_done, NULL);
  if (r < 0) protocol_done(r, 0, NULL);
}

static void lights_done(int32_t result, int32_t count, void *arg) {
  (void)count, (void)arg;
  if (result) diag.light_error = result;
  else diag.lights++;
  dev.busy = 0;
}

/* ---- Ctrl + Alt + Delete ---- */
/* Asks the system for a normal restart: it closes what runs, as the power menu does. If that hangs, what programs have
 * written so far is at least sent to the drives. A thread of its own, so that no call here can hold up the force. */
static int restart_nicely(SceSize args, void *argp) {
  (void)args, (void)argp;
  kscePowerRequestColdReset();
  ksceKernelDelayThread(10 * 1000 * 1000);
  ksceIoSync("ux0:", 0);
  ksceIoSync("ur0:", 0);
  return ksceKernelExitDeleteThread(0);
}

static void restart(void) {
  if (at_boot) ksceIoRemove(BOOT_FILE); /* asked for, so not a failed start */
  SceUID t = ksceKernelCreateThread("usbkbd_restart", restart_nicely, 0x60, 0x1000, 0, 0, NULL);
  if (t >= 0) ksceKernelStartThread(t, 0, NULL);
  ksceKernelDelayThread(15 * 1000 * 1000);
  /* Still here: the power controller resets the console at once. */
  ksceSysconSetPowerMode(SCE_SYSCON_RESET_TYPE_COLD_RESET, 0);
}

static void usb_start(void);

/* Sets the lock lights when they change. The only user of the control pipe once the keyboard is set up. */
static int worker(SceSize args, void *argp) {
  (void)args, (void)argp;
  if (at_boot) {
    ksceKernelDelayThread(20 * 1000 * 1000);
    usb_start();
  }
  for (;;) {
    ksceKernelDelayThread(10 * 1000);
    if (reboot_asked) reboot_asked = 0, restart();
    if (tell_enum) tell_enum = 0, hints_send(0);
    if (tell_read) tell_read = 0, trace(F_KEYS, 0, NULL, 0, 0, 0), hints_send(1);
    if (dev.attached && dev.media_loaded) {
      int size = dev.media_loaded;
      dev.media_loaded = 0;
      if ((mdiag.found = media_parse(&media, media_description, size)) > 0) media_next();
    }
    int want = state.locks;
    if (!dev.attached || !dev.ready || dev.busy || want == dev.lights_sent) continue;
    dev.lights_sent = want;
    light_buffer[0] = want;
    /* SET_REPORT, output report 0 */
    SceUsbdDeviceRequest rq = {.bmRequestType = 0x21, .bRequest = 9, .wValue = 0x0200, .wIndex = dev.iface, .wLength = 1};
    dev.busy = 1;
    int r = ksceUsbdControlTransfer(dev.control, &rq, light_buffer, lights_done, NULL);
    if (r < 0) lights_done(r, 0, NULL);
  }
  return 0;
}

/* The device's boot keyboard interface, or NULL. NULL too for anything that is also storage: that is not ours. */
static SceUsbdInterfaceDescriptor *keyboard_interface(int device) {
  SceUsbdInterfaceDescriptor *i = NULL, *found = NULL;
  while ((i = ksceUsbdScanStaticDescriptor(device, i, SCE_USBD_DESCRIPTOR_INTERFACE))) {
    if (i->bInterfaceClass == 8) return NULL;
    if (!found && i->bInterfaceClass == 3 && i->bInterfaceSubclass == 1 && i->bInterfaceProtocol == 1) found = i;
  }
  return found;
}

static int usb_probe(int device) {
  diag.probes++;
  return !dev.attached && keyboard_interface(device) ? SCE_USBD_PROBE_SUCCEEDED : SCE_USBD_PROBE_FAILED;
}

static int attach_failed(int step, int error) {
  diag.attach_step = step, diag.attach_error = error;
  dev.attached = 0;
  if (dev.in > 0) ksceUsbdClosePipe(dev.in);
  if (dev.control > 0) ksceUsbdClosePipe(dev.control);
  if (dev.media_in > 0) ksceUsbdClosePipe(dev.media_in);
  dev.in = dev.control = dev.media_in = 0;
  return SCE_USBD_ATTACH_FAILED;
}

/* The interface's endpoint that reports keys, or NULL. */
static SceUsbdEndpointDescriptor *interrupt_in(int device, SceUsbdInterfaceDescriptor *i) {
  void *at = i;
  for (int n = 0; n < i->bNumEndpoints; n++) {
    SceUsbdEndpointDescriptor *x = ksceUsbdScanStaticDescriptor(device, at, SCE_USBD_DESCRIPTOR_ENDPOINT);
    if (!x) break;
    if ((x->bEndpointAddress & 0x80) && (x->bmAttributes & 3) == 3) return x;
    at = x;
  }
  return NULL;
}

/* Another HID interface beside the keyboard's that is not a mouse: volume keys, if there are any, are there. */
static void media_attach(int device) {
  SceUsbdInterfaceDescriptor *i = NULL;
  mdiag.interface = -1, mdiag.found = 0;
  while ((i = ksceUsbdScanStaticDescriptor(device, i, SCE_USBD_DESCRIPTOR_INTERFACE))) {
    if (i->bInterfaceClass != 3 || i->bInterfaceProtocol != 0 || i->bInterfaceNumber == dev.iface) continue;
    SceUsbdEndpointDescriptor *e = interrupt_in(device, i);
    /* HID descriptor: the description's type is byte 6, its size bytes 7 and 8 */
    const uint8_t *h = ksceUsbdScanStaticDescriptor(device, i, SCE_USBD_DESCRIPTOR_HID);
    if (!e || !h || h[0] < 9 || h[6] != SCE_USBD_DESCRIPTOR_REPORT || e->wMaxPacketSize < 1 || e->wMaxPacketSize > sizeof media_buffer) continue;
    int size = h[7] | h[8] << 8;
    if (size < 1 || size > (int)sizeof media_description) continue;
    mdiag.interface = i->bInterfaceNumber, mdiag.endpoint = e->bEndpointAddress, mdiag.size = size;
    dev.media_iface = i->bInterfaceNumber, dev.media_packet = e->wMaxPacketSize, dev.media_size = size;
    dev.media_in = ksceUsbdOpenPipe(device, e);
    mdiag.result = dev.media_in;
    return;
  }
}

static int usb_attach(int device) {
  diag.attaches++;
  if (dev.attached) return SCE_USBD_ATTACH_FAILED;
  memset(&dev, 0, sizeof dev);
  SceUsbdInterfaceDescriptor *i = keyboard_interface(device);
  if (!i) return attach_failed(1, 0);
  /* Only this interface's endpoints: a combined keyboard's other interfaces follow it in the same list. */
  SceUsbdEndpointDescriptor *e = interrupt_in(device, i);
  if (!e || e->wMaxPacketSize < 8 || e->wMaxPacketSize > sizeof in_buffer) return attach_failed(2, e ? e->wMaxPacketSize : 0);
  SceUsbdConfigurationDescriptor *c = ksceUsbdScanStaticDescriptor(device, NULL, SCE_USBD_DESCRIPTOR_CONFIGURATION);
  if (!c) return attach_failed(3, 0);
  dev.device = device;
  dev.iface = i->bInterfaceNumber;
  dev.packet = e->wMaxPacketSize;
  diag.endpoint = e->bEndpointAddress, diag.attributes = e->bmAttributes, diag.interval = e->bInterval;
  diag.set_config = diag.set_protocol = 1;
  if ((dev.in = ksceUsbdOpenPipe(device, e)) <= 0) return attach_failed(4, dev.in);
  if ((dev.control = ksceUsbdOpenPipe(device, NULL)) <= 0) return attach_failed(5, dev.control);
  media_attach(device);
  dev.attached = 1; /* before the transfer: its callback may run at once */
  int r = ksceUsbdSetConfiguration(dev.control, c->bConfigurationValue, config_done, NULL);
  if (r < 0) return attach_failed(6, r);
  uint64_t now = ksceKernelGetSystemTimeWide();
  LOCKED(seen = 1; kb_release_all(&state, now)); /* a first, empty report: peek always has something to show */
  read_next(); /* before the setup is over, as tvikey does */
  trace(F_ATTACH, 0, NULL, 0, 0, 0);
  tell_enum = 1;
  diag.attach_step = 0;
  return SCE_USBD_ATTACH_SUCCEEDED;
}

static int usb_detach(int device) {
  if (!dev.attached || dev.device != device) return SCE_USBD_DETACH_FAILED;
  diag.detaches++;
  trace(F_DETACH, 0, NULL, 0, 0, 0);
  dev.attached = 0;
  if (dev.in > 0) ksceUsbdClosePipe(dev.in);
  if (dev.control > 0) ksceUsbdClosePipe(dev.control);
  if (dev.media_in > 0) ksceUsbdClosePipe(dev.media_in);
  dev.in = dev.control = dev.media_in = 0;
  media_held_now = media_pressed = 0;
  uint64_t now = ksceKernelGetSystemTimeWide();
  LOCKED(kb_release_all(&state, now));
  tell_enum = tell_read = 1;
  return SCE_USBD_DETACH_SUCCEEDED;
}

static const SceUsbdDriver driver = {"usbkbd", usb_probe, usb_attach, usb_detach};

/* Unregistering goes by name: this stands for Sony's driver of that name. */
static int refuse(int device) {
  (void)device;
  return SCE_USBD_PROBE_FAILED;
}
static const SceUsbdDriver usb_charge = {"usb_charge", refuse, refuse, refuse};

static void usb_start(void) {
  /* Before registering ours, so that a keyboard already plugged in is let go and offered to it. */
  diag.unregister_charge = ksceUsbdUnregisterDriver(&usb_charge);
  diag.register_driver = ksceUsbdRegisterDriver(&driver);
}

/* ---- SceHid side: the hooks run inside the calling program's system call ---- */
static tai_hook_ref_t enumerate_ref, read_ref, peek_ref;
static SceUID enumerate_uid = -1, read_uid = -1, peek_uid = -1;

static int enumerate_hook(int *handles, int count) {
  int r = TAI_CONTINUE(int, enumerate_ref, handles, count);
  /* Once seen, the keyboard stays listed: programs such as SDL look only once, and replugging then just works. */
  /* recorded as a: what the system itself found */
  if (!seen || r < 0 || r >= count || !handles) return record(F_ENUM, r, count, r);
  int h = HANDLE;
  int e = ksceKernelCopyToUser(handles + r, &h, sizeof h);
  return record(F_ENUM, r, count, e < 0 ? e : r + 1);
}

static int give_reports(KbReport *user, int max, int peek) {
  if (!user || max < 0) return 0x80020006; /* SCE_KERNEL_ERROR_ILLEGAL_ADDR */
  if (max > MAX_REPORTS) max = MAX_REPORTS;
  KbReport out[MAX_REPORTS];
  int n = 0;
  int32_t pid = ksceKernelGetProcessId();
  uint64_t now = ksceKernelGetSystemTimeWide();
  int text = 0; /* the system's text input: it signs up for alerts, and peeks */
  LOCKED({
    n = kb_read(&state, pid, out, max, peek, now);
    for (int i = 0; peek && i < HINTS; i++) text |= hints[i].guid && hints[i].read && hints[i].pid == pid;
  });
  for (int i = 0; text && i < n; i++) kb_for_text(&out[i]);
  if (n > 0) {
    int e = ksceKernelCopyToUser(user, out, n * sizeof *out);
    if (e < 0) return e;
  }
  return n;
}

static int read_hook(SceUInt32 handle, KbReport *reports, int count) {
  if (handle != HANDLE) return record(F_READ, handle, count, TAI_CONTINUE(int, read_ref, handle, reports, count));
  return record(F_READ, handle, count, give_reports(reports, count, 0));
}

static int peek_hook(SceUInt32 handle, KbReport *reports, int count) {
  /* "Is the plugin there?": without it, the system refuses this handle. */
  if (handle == HANDLE && !reports && !count) return VERSION;
  /* usbkbd_volume.suprx: which volume keys to act on now; and how the last one went, for the status file */
  if (handle == HANDLE && !reports && count == -1) return mdiag.asked++, volume_keys();
  if (handle == HANDLE && count <= -100) {
    mdiag.volume = -100 - count, mdiag.set_result = (int)reports;
    return trace(F_VOLUME, 0, NULL, mdiag.volume, 0, mdiag.set_result), 0;
  }
  if (handle != HANDLE) return record(F_PEEK, handle, count, TAI_CONTINUE(int, peek_ref, handle, reports, count));
  return record(F_PEEK, handle, count, give_reports(reports, count, 1));
}

/* The others go on to the system unchanged. Their arguments are not documented: four registers are passed along. */
#define PASS(name, fn, also)                                     \
  static tai_hook_ref_t name##_ref;                              \
  static SceUID name##_uid = -1;                                 \
  static int name##_hook(int a, int b, int c, int d) {           \
    int r = TAI_CONTINUE(int, name##_ref, a, b, c, d);           \
    record(fn, a, b, r);                                         \
    also;                                                        \
    return r;                                                    \
  }
PASS(reg_enum, F_REG_ENUM, if (r >= 0) hint_add(a, 0))
PASS(unreg_enum, F_UNREG_ENUM, hint_remove(a, 0))
PASS(reg_read, F_REG_READ, if (r >= 0) hint_add(a, 1))
PASS(unreg_read, F_UNREG_READ, hint_remove(a, 1))
static tai_hook_ref_t clear_ref;
static SceUID clear_uid = -1;
static int clear_hook(int a, int b, int c, int d) {
  if (a != HANDLE) return record(F_CLEAR, a, b, TAI_CONTINUE(int, clear_ref, a, b, c, d));
  int32_t pid = ksceKernelGetProcessId();
  uint64_t now = ksceKernelGetSystemTimeWide();
  LOCKED(kb_clear(&state, pid, now));
  return record(F_CLEAR, a, b, 0);
}

static void unhook(void) {
#define UNHOOK(name) if (name##_uid >= 0) taiHookReleaseForKernel(name##_uid, name##_ref)
  UNHOOK(reg_enum);
  UNHOOK(unreg_enum);
  UNHOOK(reg_read);
  UNHOOK(unreg_read);
  UNHOOK(clear);
  if (enumerate_uid >= 0) taiHookReleaseForKernel(enumerate_uid, enumerate_ref);
  if (read_uid >= 0) taiHookReleaseForKernel(read_uid, read_ref);
  if (peek_uid >= 0) taiHookReleaseForKernel(peek_uid, peek_ref);
}

static int other_hooks;

/* ---- status file ---- */
/* USB callbacks must not write files, so a thread does, for the first hour and only when something changed. */
static int status_thread(SceSize args, void *argp) {
  (void)args, (void)argp;
  static char text[5120], last[5120];
  for (int s = 0; s < 3600; s++) {
    if (at_boot && s == 60) ksceIoRemove(BOOT_FILE); /* the start went well */
    int n = snprintf(text, sizeof text,
                     "usbkbd 1.3 (status stops after an hour), loaded %s: charge 0x%08X, driver 0x%08X\n"
                     "probes %d, attaches %d, detaches %d, attached %d, step %d error 0x%08X\n"
                     "endpoint %02X type %02X size %d interval %d, config 0x%08X, protocol 0x%08X, ready %d\n"
                     "reads %d, REPORTS %d, empty %d, last size %d, errors %d last 0x%08X\n"
                     "lights set %d, error 0x%08X, other hooks %d, alerts sent %d error 0x%08X\n",
                     at_boot ? "AT STARTUP" : "by a program", diag.unregister_charge, diag.register_driver, diag.probes, diag.attaches, diag.detaches, dev.attached,
                     diag.attach_step, diag.attach_error, diag.endpoint, diag.attributes, dev.packet, diag.interval,
                     diag.set_config, diag.set_protocol, dev.ready, diag.reads, diag.reports, diag.empty, diag.last_count,
                     diag.read_errors, diag.last_read_error, diag.lights, diag.light_error,
                     other_hooks, hints_sent, hint_error);
    n += snprintf(text + n, sizeof text - n, "volume keys: interface %d endpoint %02X, description %d result 0x%08X, FOUND %d\n"
                  "volume: key reports %d, errors %d, helper %s, volume %d, last set 0x%08X\n",
                  mdiag.interface, mdiag.endpoint, mdiag.size, mdiag.result, mdiag.found, mdiag.reports, mdiag.errors, mdiag.asked ? "RUNNING" : "not seen", mdiag.volume, mdiag.set_result);
    if (mdiag.interface >= 0 && !mdiag.found) { /* to learn why */
      for (int i = 0; i < mdiag.size && i < 200; i++) n += snprintf(text + n, sizeof text - n, "%02X%s", media_description[i], i % 50 == 49 ? "\n" : "");
      n += snprintf(text + n, sizeof text - n, "\n");
    }
    static Event now[EVENTS];
    unsigned count;
    LOCKED(memcpy(now, events, sizeof now); count = event_count);
    for (unsigned i = 0; i < count && n > 0 && n < (int)sizeof text - 120; i++) {
      if (i == FIRST && count > EVENTS) i = count - (EVENTS - FIRST); /* the ones between are gone */
      Event *e = &now[slot(i)];
      n += snprintf(text + n, sizeof text - n, "%u.%03u %-9s %08X %-15s x%d  a %08X b %08X -> %08X\n", e->ms / 1000,
                    e->ms % 1000, e->title, e->pid, names[e->fn], e->times, e->a, e->b, e->ret);
    }
    if (n > 0 && n < (int)sizeof text && strncmp(text, last, sizeof text)) {
      SceUID f = ksceIoOpen(STATUS_FILE, SCE_O_WRONLY | SCE_O_CREAT | SCE_O_TRUNC, 0666);
      if (f >= 0) {
        ksceIoWrite(f, text, n);
        ksceIoClose(f);
      }
      memcpy(last, text, sizeof last);
    }
    ksceKernelDelayThread(1000 * 1000);
  }
  return ksceKernelExitDeleteThread(0);
}

/* ---- loaded from the plugin list, while the console starts ---- */
/* A plugin that hangs the start would hang every start. So a file marks a start as unfinished; the next start that finds
 * it leaves the plugin out, once. The status thread removes it when the console has been up for a minute. */

static int boot_ok(void) {
  ksceIoMkdir("ur0:data", 0777);
  SceUID f = ksceIoOpen(BOOT_FILE, SCE_O_RDONLY, 0);
  if (f >= 0) {
    ksceIoClose(f);
    ksceIoRemove(BOOT_FILE);
    f = ksceIoOpen(STATUS_FILE, SCE_O_WRONLY | SCE_O_CREAT | SCE_O_TRUNC, 0666);
    if (f >= 0) {
      static const char why[] = "usbkbd 1.3: LEFT OUT of this start, because the last one did not last a minute\n";
      ksceIoWrite(f, why, sizeof why - 1);
      ksceIoClose(f);
    }
    return 0;
  }
  f = ksceIoOpen(BOOT_FILE, SCE_O_WRONLY | SCE_O_CREAT | SCE_O_TRUNC, 0666);
  if (f < 0) return 0; /* no safety, no plugin */
  ksceIoWrite(f, "starting\n", 9);
  ksceIoClose(f);
  ksceIoSync("ur0:", 0);
  return 1;
}

int module_start(SceSize args, void *argp) {
  (void)args, (void)argp;
  at_boot = ksceKernelGetSystemTimeWide() < 40 * 1000 * 1000;
  if (at_boot && !boot_ok()) return SCE_KERNEL_START_NO_RESIDENT;
  /* Hooks first: if one fails, nothing about USB has been touched yet. */
#define HOOK(name, nid) \
  name##_uid = taiHookFunctionExportForKernel(KERNEL_PID, &name##_ref, "SceHid", 0xE23FAD62, nid, name##_hook)
  HOOK(enumerate, 0x34BDFACE);
  HOOK(read, 0x224A8AD8);
  HOOK(peek, 0x91F5D4BE);
  if (enumerate_uid < 0 || read_uid < 0 || peek_uid < 0) {
    unhook();
    return SCE_KERNEL_START_FAILED;
  }
  /* These only add to it: the plugin works without them. */
  HOOK(reg_enum, 0x743A066F);
  HOOK(unreg_enum, 0x8068D61E);
  HOOK(reg_read, 0x1C740A7A);
  HOOK(unreg_read, 0xF73C5FBA);
  HOOK(clear, 0x67C01C34);
  other_hooks = (reg_enum_uid >= 0) + (unreg_enum_uid >= 0) + (reg_read_uid >= 0) + (unreg_read_uid >= 0) + (clear_uid >= 0);
  /* At startup the USB part waits for the system to be up (see worker). */
  if (!at_boot) usb_start();
  if (diag.register_driver < 0) {
    unhook();
    return SCE_KERNEL_START_FAILED;
  }
  SceUID w = ksceKernelCreateThread("usbkbd_worker", worker, 0x60, 0x2000, 0, 0, NULL);
  if (w >= 0) ksceKernelStartThread(w, 0, NULL);
  SceUID t = ksceKernelCreateThread("usbkbd_status", status_thread, 0xA0, 0x2000, 0, 0, NULL);
  if (t >= 0) ksceKernelStartThread(t, 0, NULL);
  return SCE_KERNEL_START_SUCCESS;
}

int module_stop(SceSize args, void *argp) {
  (void)args, (void)argp;
  return SCE_KERNEL_STOP_CANCEL; /* a program may be inside a hook, a transfer may be running: reboot instead */
}

int _start(SceSize args, void *argp) __attribute__((weak, alias("module_start")));
