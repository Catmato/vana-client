#include "media.h"

#define RANGES 24
#define IDS 16
typedef struct { uint32_t min, max; } Range; /* page << 16 | usage */
typedef struct { uint32_t page, size, count, id; int32_t min; } Global;

/* Where `usage` comes in the list, or -1. */
static int32_t place(const Range *r, int n, uint32_t usage) {
  uint32_t at = 0;
  for (int i = 0; i < n; i++) {
    if (usage >= r[i].min && usage <= r[i].max) return at + (usage - r[i].min);
    at += r[i].max - r[i].min + 1;
    if (at > 0xFFFF) return -1;
  }
  return -1;
}

int media_parse(MediaMap *m, const uint8_t *d, int size) {
  static const struct { uint32_t usage; uint8_t key; } wanted[] = {
      {0x0C00E9, MEDIA_UP}, {0x0C00EA, MEDIA_DOWN}, {0x0C00E2, MEDIA_MUTE}};
  Global g = {0}, stack[4];
  int depth = 0, ranges = 0, ids = 0, have_min = 0;
  Range r[RANGES];
  struct { uint32_t id, bits; } at[IDS];
  uint32_t low = 0;
  m->count = m->ids = 0;
  for (int p = 0; p < size;) {
    int b = d[p], n = b & 3;
    if (b == 0xFE) { /* long item */
      if (p + 1 >= size) break;
      p += 3 + d[p + 1];
      continue;
    }
    if (n == 3) n = 4;
    if (p + 1 + n > size) break;
    uint32_t v = 0;
    for (int i = 0; i < n; i++) v |= (uint32_t)d[p + 1 + i] << 8 * i;
    int32_t s = n == 1 ? (int8_t)v : n == 2 ? (int16_t)v : (int32_t)v;
    uint32_t usage = n == 4 ? v : g.page << 16 | v;
    p += 1 + n;
    switch (b & 0xFC) {
      case 0x04: g.page = v & 0xFFFF; break;
      case 0x14: g.min = s; break;
      case 0x74: g.size = v; break;
      case 0x94: g.count = v; break;
      case 0x84: g.id = v & 0xFF, m->ids = 1; break;
      case 0xA4: if (depth < 4) stack[depth++] = g; break;
      case 0xB4: if (depth) g = stack[--depth]; break;
      case 0x08: if (ranges < RANGES) r[ranges++] = (Range){usage, usage}; break;
      case 0x18: low = usage, have_min = 1; break;
      case 0x28:
        if (have_min && usage >= low && ranges < RANGES) r[ranges++] = (Range){low, usage};
        have_min = 0;
        break;
      case 0x80: { /* input */
        int i = 0;
        while (i < ids && at[i].id != g.id) i++;
        if (i == IDS) return m->count;
        if (i == ids) at[ids].id = g.id, at[ids++].bits = 0;
        uint32_t start = at[i].bits;
        /* Nothing a 64-byte report could hold: give up rather than count wrong. */
        if (g.size > 32 || g.count > 512 || start + g.size * g.count > 512) return m->count;
        at[i].bits += g.size * g.count;
        if (!(v & 1) && g.size) /* not padding */
          for (int w = 0; w < 3; w++) {
            int32_t where = place(r, ranges, wanted[w].usage);
            if (where < 0 || m->count == MEDIA_FIELDS) continue;
            MediaField f = {.id = g.id, .key = wanted[w].key, .size = g.size};
            if (v & 2) { /* one element for each usage */
              if ((uint32_t)where >= g.count) continue;
              f.any = 1, f.count = 1, f.bit = start + where * g.size;
            } else { /* elements that name the usage held */
              f.count = g.count, f.bit = start, f.value = (uint32_t)(where + g.min);
              if (g.size < 32) f.value &= (1u << g.size) - 1;
            }
            m->fields[m->count++] = f;
          }
        ranges = have_min = 0;
        break;
      }
      case 0x90: case 0xB0: case 0xA0: case 0xC0: ranges = have_min = 0; break; /* other main items end the list too */
    }
  }
  return m->count;
}

int media_held(const MediaMap *m, const uint8_t *report, int size) {
  int id = 0, held = 0, mine = 0;
  if (m->ids) {
    if (size < 1) return -1;
    id = *report++, size--;
  }
  for (int i = 0; i < m->count; i++) {
    const MediaField *f = &m->fields[i];
    if (f->id != id) continue;
    mine = 1;
    for (int e = 0; e < f->count; e++) {
      uint32_t v = 0;
      int bit = f->bit + e * f->size;
      if (bit + f->size > size * 8) break;
      for (int k = 0; k < f->size; k++) v |= (uint32_t)(report[(bit + k) / 8] >> (bit + k) % 8 & 1) << k;
      if (f->any ? v != 0 : v == f->value) held |= f->key;
    }
  }
  return mine ? held : -1;
}
