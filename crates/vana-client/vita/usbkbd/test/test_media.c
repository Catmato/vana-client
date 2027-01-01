/* gcc -fsanitize=address,undefined test/test_media.c src/media.c -o t && ./t */
#include <assert.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include "../src/media.h"
#define B(...) (const uint8_t[]){__VA_ARGS__}, sizeof (uint8_t[]){__VA_ARGS__}
int main(void) {
  MediaMap m;
  /* One 16-bit usage; report IDs; a system control collection before it (a common office keyboard layout). */
  const uint8_t a[] = {0x05, 1, 0x09, 0x80, 0xA1, 1, 0x85, 2, 0x19, 0x81, 0x29, 0x83, 0x15, 0, 0x25, 1, 0x75, 1, 0x95, 3, 0x81, 2,
                       0x95, 5, 0x81, 1, 0xC0, 0x05, 0x0C, 0x09, 1, 0xA1, 1, 0x85, 3, 0x15, 0, 0x26, 0x3C, 2, 0x19, 0, 0x2A,
                       0x3C, 2, 0x75, 16, 0x95, 1, 0x81, 0, 0xC0};
  assert(media_parse(&m, a, sizeof a) == 3 && m.ids);
  assert(media_held(&m, B(3, 0xE9, 0)) == MEDIA_UP && media_held(&m, B(3, 0xEA, 0)) == MEDIA_DOWN);
  assert(media_held(&m, B(3, 0xE2, 0)) == MEDIA_MUTE && media_held(&m, B(3, 0, 0)) == 0 && media_held(&m, B(3, 0xCD, 0)) == 0);
  assert(media_held(&m, B(2, 1)) == -1 && media_held(&m, B(3)) == 0 && media_held(&m, a, 0) == -1);
  /* One bit each, from the forum's example: next, previous, stop, play, mute, up, down, padding. */
  const uint8_t b[] = {0x05, 0x0C, 0x09, 1, 0xA1, 1, 0x85, 2, 0x15, 0, 0x25, 1, 0x75, 1, 0x95, 7, 0x09, 0xB5, 0x09, 0xB6, 0x09,
                       0xB7, 0x09, 0xCD, 0x09, 0xE2, 0x09, 0xE9, 0x09, 0xEA, 0x81, 2, 0x95, 1, 0x81, 1, 0xC0};
  assert(media_parse(&m, b, sizeof b) == 3);
  assert(media_held(&m, B(2, 0x10)) == MEDIA_MUTE && media_held(&m, B(2, 0x20)) == MEDIA_UP);
  assert(media_held(&m, B(2, 0x60)) == (MEDIA_UP | MEDIA_DOWN) && media_held(&m, B(2, 0x0F)) == 0);
  /* An array that numbers a list of usages from 1; no report IDs; output items do not move the input bits. */
  const uint8_t c[] = {0x05, 0x0C, 0x09, 1, 0xA1, 1, 0x15, 1, 0x25, 3, 0x75, 8, 0x95, 1, 0x91, 1, 0x0A, 0xE2, 0, 0x0A, 0xE9, 0, 0x0A, 0xEA,
                       0, 0x95, 2, 0x81, 0, 0xC0};
  assert(media_parse(&m, c, sizeof c) == 3 && !m.ids);
  assert(media_held(&m, B(1, 0)) == MEDIA_MUTE && media_held(&m, B(0, 2)) == MEDIA_UP && media_held(&m, B(3, 2)) == 3);
  /* No volume keys: a mouse-like one. */
  assert(media_parse(&m, B(0x05, 1, 0x09, 2, 0xA1, 1, 0x19, 0xE0, 0x29, 0xEF, 0x75, 1, 0x95, 16, 0x81, 2, 0xC0)) == 0);
  /* Nonsense must not read or write out of bounds. */
  srand(1);
  for (int i = 0; i < 300000; i++) {
    int n = rand() % 80;
    uint8_t *d = malloc(n + 1), *r = malloc(9);
    for (int k = 0; k < n; k++) d[k] = i & 1 && n <= (int)sizeof a ? a[k] ^ (rand() % 12 ? 0 : rand()) : rand();
    for (int k = 0; k < 9; k++) r[k] = rand();
    uint8_t *e = realloc(d, n ? n : 1);
    media_parse(&m, e, n);
    assert(m.count <= MEDIA_FIELDS);
    media_held(&m, r, rand() % 10);
    free(e), free(r);
  }
  puts("ok");
}
