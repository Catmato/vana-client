#include "kbstate.h"

static int held(const uint8_t k[6], uint8_t u) {
  for (int i = 0; i < 6; i++)
    if (k[i] == u) return 1;
  return 0;
}

static void store(KbState *s, uint8_t mods, uint64_t now) {
  KbReport *r = &s->ring[s->head % KB_RING];
  *r = (KbReport){.modifiers = {mods, s->locks}, .timestamp = now};
  for (int i = 0; i < 6; i++) r->keycodes[i] = s->keys[i];
  s->head++;
}

int kb_push(KbState *s, const uint8_t boot[8], uint64_t now) {
  static const uint8_t lock_keys[3] = {0x53, 0x39, 0x47}; /* Num, Caps, Scroll: bits 1, 2, 4 */
  const uint8_t *k = boot + 2;
  int changed = boot[0] != s->mods;
  /* Codes 1..3 are errors, 1 being "too many keys held": the keys are unknown, so they stay as they were. */
  int error = 0;
  for (int i = 0; i < 6; i++) error |= k[i] >= 1 && k[i] <= 3;
  if (!error) {
    for (int i = 0; i < 3; i++)
      if (held(k, lock_keys[i]) && !held(s->keys, lock_keys[i])) s->locks ^= 1 << i;
    for (int i = 0; i < 6; i++) {
      changed |= s->keys[i] != k[i];
      s->keys[i] = k[i];
    }
  }
  s->mods = boot[0];
  if (changed) store(s, s->mods, now);
  return changed;
}

int kb_reboot_keys(const KbState *s) {
  return (s->mods & 0x11) && (s->mods & 0x44) && held(s->keys, 0x4C);
}

void kb_release_all(KbState *s, uint64_t now) {
  for (int i = 0; i < 6; i++) s->keys[i] = 0;
  s->mods = 0;
  store(s, 0, now);
}

static KbReader *reader(KbState *s, int32_t pid, uint64_t now) {
  KbReader *old = &s->readers[0];
  for (int i = 0; i < KB_READERS; i++) {
    KbReader *r = &s->readers[i];
    if (r->pid == pid) {
      if (now - r->seen > KB_STALE_US && s->head - r->next > 1) r->next = s->head - 1;
      return r;
    }
    if (r->seen < old->seen) old = r;
  }
  /* New: starts from now. What was typed before is not its business. */
  *old = (KbReader){.pid = pid, .next = s->head};
  return old;
}

void kb_for_text(KbReport *r) {
  /* 1 End, 2 Down, 3 PgDn, 4 Left, 5 nothing, 6 Right, 7 Home, 8 Up, 9 PgUp, 0 nothing (Insert), . Delete */
  static const uint8_t keys[] = {0x4D, 0x51, 0x4E, 0x50, 0, 0x4F, 0x4A, 0x52, 0x4B, 0, 0x4C};
  for (int i = 0; i < 6; i++) {
    uint8_t k = r->keycodes[i];
    /* F1..F12, Print Screen, Scroll Lock, Pause, Insert; Num Lock; Menu, Power; F13 and the rarer ones after it */
    if ((k >= 0x3A && k <= 0x49) || k == 0x53 || k == 0x65 || k == 0x66 || (k >= 0x68 && k <= 0x84)) k = 0;
    else if (k >= 0x59 && k <= 0x63 && !(r->modifiers[1] & 1)) k = keys[k - 0x59];
    r->keycodes[i] = k;
  }
}

void kb_clear(KbState *s, int32_t pid, uint64_t now) {
  KbReader *r = reader(s, pid, now);
  r->seen = now;
  r->next = s->head;
}

int kb_read(KbState *s, int32_t pid, KbReport *out, int max, int peek, uint64_t now) {
  KbReader *r = reader(s, pid, now);
  r->seen = now;
  if (s->head - r->next > KB_RING) r->next = s->head - KB_RING;
  int n = 0;
  uint32_t at = r->next;
  /* The system's text input only ever peeks: it must see the newest reports, or it would stop at the oldest few. */
  if (peek && max > 0 && s->head - at > (uint32_t)max) at = s->head - max;
  for (; n < max && at != s->head; n++, at++) out[n] = s->ring[at % KB_RING];
  /* Nothing new: peek shows the newest report again, so that the caller learns what is held and sees a keyboard. */
  if (peek && !n && max > 0 && s->head) out[n++] = s->ring[(s->head - 1) % KB_RING];
  if (!peek) r->next = at;
  return n;
}
