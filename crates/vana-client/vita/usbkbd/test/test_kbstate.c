#include <assert.h>
#include <stdio.h>
#include <string.h>
#include "../src/kbstate.h"
#define PUSH(t, ...) kb_push(&s, (uint8_t[8]){__VA_ARGS__}, t)
int main(void) {
  static KbState s;
  KbReport r[KB_RING + 8];
  PUSH(10, 0, 0, 4);
  assert(kb_read(&s, 1, r, 16, 0, 11) == 0); /* typed before it first read: not delivered */
  PUSH(12, 2, 0, 5);
  PUSH(13, 0, 0, 0);
  assert(kb_read(&s, 1, r, 16, 1, 14) == 2); /* peek keeps them */
  assert(kb_read(&s, 1, r, 1, 0, 14) == 1 && r[0].modifiers[0] == 2 && r[0].keycodes[0] == 5 && r[0].timestamp == 12);
  assert(kb_read(&s, 1, r, 16, 0, 14) == 1 && r[0].keycodes[0] == 0);
  assert(kb_read(&s, 1, r, 16, 0, 14) == 0);
  assert(kb_read(&s, 1, r, 16, 1, 14) == 1 && r[0].keycodes[0] == 0 && kb_read(&s, 1, r, 16, 0, 14) == 0); /* peek shows the newest again */
  /* Two programs each get every key. */
  kb_read(&s, 2, r, 16, 0, 15);
  PUSH(16, 0, 0, 6);
  assert(kb_read(&s, 1, r, 16, 0, 17) == 1 && kb_read(&s, 2, r, 16, 0, 17) == 1);
  /* Caps Lock flips once per press, not per report; the light bit is 2. */
  PUSH(18, 0, 0, 0x39), PUSH(19, 0, 0, 0x39, 4);
  assert(s.locks == 2);
  PUSH(20, 0, 0, 0), PUSH(21, 0, 0, 0x39);
  assert(s.locks == 0);
  PUSH(21, 0, 0, 0x53);
  assert(s.locks == 1);
  PUSH(21, 0, 0, 0x47);
  assert(s.locks == 5);
  /* A keyboard repeating itself adds nothing; a change of the modifiers alone does. */
  PUSH(21, 0x05, 0, 0x4C);
  assert(kb_reboot_keys(&s));
  PUSH(21, 0x50, 0, 4, 0x4C);
  assert(kb_reboot_keys(&s));
  PUSH(21, 0x01, 0, 0x4C);
  assert(!kb_reboot_keys(&s));
  PUSH(21, 0x05, 0, 0x2A);
  assert(!kb_reboot_keys(&s));
  PUSH(21, 0, 0, 0x47);
  uint32_t head = s.head;
  assert(PUSH(21, 0, 0, 0x47) == 0 && s.head == head && PUSH(21, 2, 0, 0x47) == 1 && PUSH(21, 0, 0, 0x47) == 1);
  /* Rollover: held keys stay held. */
  PUSH(22, 0, 0, 7, 8);
  PUSH(23, 1, 0, 1, 1, 1, 1, 1, 1);
  assert(s.keys[0] == 7 && s.keys[1] == 8 && s.ring[(s.head - 1) % KB_RING].modifiers[0] == 1);
  kb_release_all(&s, 24);
  assert(kb_read(&s, 1, r, 64, 0, 25) > 0 && s.keys[0] == 0);
  /* A reader that was away gets the newest state only. */
  for (int i = 0; i < 10; i++) PUSH(30 + i, 0, 0, 4 + i);
  assert(kb_read(&s, 1, r, 64, 0, 40 + 2 * KB_STALE_US) == 1 && r[0].keycodes[0] == 13);
  /* A full ring hands out the newest KB_RING, in order. */
  uint64_t t = 50 + 2 * KB_STALE_US;
  for (int i = 0; i < 100; i++) PUSH(t + i, 0, 0, 4 + i);
  assert(kb_read(&s, 1, r, KB_RING + 8, 0, t + 100) == KB_RING && r[0].keycodes[0] == 40 && r[63].keycodes[0] == 103);
  /* More programs than slots: the longest unused makes way. The sequence number wrapping is fine. */
  s.head = 0xFFFFFFFE;
  for (int p = 100; p < 100 + KB_READERS; p++) kb_read(&s, p, r, 1, 0, t + 200 + p);
  for (int i = 0; i < 4; i++) PUSH(t + 400, 0, 0, 20 + i);
  assert(kb_read(&s, 110, r, 16, 0, t + 401) == 4 && r[3].keycodes[0] == 23);
  /* Peeking without ever reading: always the newest, oldest of them first. */
  memset(&s, 0, sizeof s);
  kb_read(&s, 7, r, 16, 1, 1);
  for (int i = 0; i < 40; i++) {
    PUSH(2 + i, 0, 0, 4 + i);
    int n = kb_read(&s, 7, r, 16, 1, 2 + i);
    assert(n == (i < 16 ? i + 1 : 16) && r[n - 1].keycodes[0] == 4 + i);
  }
  assert(r[0].keycodes[0] == 4 + 24);
  kb_clear(&s, 7, 50);
  assert(kb_read(&s, 7, r, 16, 0, 50) == 0 && kb_read(&s, 7, r, 16, 1, 50) == 1 && r[0].keycodes[0] == 43);
  KbReport p = {.keycodes = {0x59, 0x5C, 0x5D, 0x60, 0x63, 0x58}};
  kb_for_text(&p);
  assert(!memcmp(p.keycodes, (uint8_t[]){0x4D, 0x50, 0, 0x52, 0x4C, 0x58}, 6));
  p = (KbReport){.modifiers = {0, 1}, .keycodes = {0x59, 0x62, 0x54, 4}};
  kb_for_text(&p);
  assert(!memcmp(p.keycodes, (uint8_t[]){0x59, 0x62, 0x54, 4, 0, 0}, 6));
  p = (KbReport){.modifiers = {2, 1}, .keycodes = {0x53, 4, 0x3A, 0x49, 0x4A, 0x39}};
  kb_for_text(&p);
  assert(!memcmp(p.keycodes, (uint8_t[]){0, 4, 0, 0, 0x4A, 0x39}, 6) && p.modifiers[0] == 2);
  puts("ok");
}
