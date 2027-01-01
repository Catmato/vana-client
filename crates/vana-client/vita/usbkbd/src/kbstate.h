/* The keyboard's state between the USB side (one writer) and the programs that read it (many readers).
 * No Vita kernel calls and no locking: the caller holds the lock. Tested on a PC by test/test_kbstate.c. */
#pragma once
#include <stdint.h>

#define KB_RING 64   /* reports kept: several seconds of fast typing */
#define KB_READERS 16
/* A reader that has been away this long (suspended, or in the background) gets only the newest state, not what was
 * typed into another program meanwhile. */
#define KB_STALE_US 1000000

/* SceHidKeyboardReport, as psp2/hid.h has it. */
typedef struct {
  uint8_t reserved;
  uint8_t modifiers[2]; /* [0] Ctrl / Shift / Alt / GUI bits; [1] lock lights: 1 Num, 2 Caps, 4 Scroll */
  uint8_t keycodes[6];
  uint8_t reserved2[7];
  uint64_t timestamp;
} KbReport;
_Static_assert(sizeof(KbReport) == 0x18, "SceHidKeyboardReport is 0x18 bytes");

typedef struct {
  int32_t pid;
  uint32_t next; /* sequence number of the next report to hand out */
  uint64_t seen; /* when it last read */
} KbReader;

typedef struct {
  KbReport ring[KB_RING];
  uint32_t head; /* sequence number of the next report to store */
  uint8_t locks;
  uint8_t mods;    /* held now */
  uint8_t keys[6]; /* held now */
  KbReader readers[KB_READERS];
} KbState;

/* An 8-byte boot report from the keyboard. Returns 1 if it changed anything: some keyboards keep repeating the same
 * report, which is not passed on. */
int kb_push(KbState *s, const uint8_t boot[8], uint64_t now);
/* Are Ctrl, Alt (either side) and Delete held? */
int kb_reboot_keys(const KbState *s);
/* The keyboard is gone: everything is released, so no key sticks. */
void kb_release_all(KbState *s, uint64_t now);
/* Makes a report fit for the system's text input. Keys that type nothing and that it does not know are left out: it types
 * their code as a letter (Num Lock, 0x53, came out as "S").
 * With Num Lock off, turns the number pad's keys into what is printed under the digits: arrows, Home, End, Page Up and
 * Down, Insert, Delete. A keyboard leaves that to the computer, and the system's text input does not do it. */
void kb_for_text(KbReport *r);
/* Forgets what `pid` has not read. */
void kb_clear(KbState *s, int32_t pid, uint64_t now);
/* Hands `pid` its unread reports, oldest first; returns how many. `peek` leaves them unread, and gives the
 * newest `max` if there are more, or the newest one again if there are none. */
int kb_read(KbState *s, int32_t pid, KbReport *out, int max, int peek, uint64_t now);
