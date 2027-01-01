/* Volume Up, Volume Down and Mute, from the keyboard's second interface. Unlike typing, every keyboard describes its own
 * layout for these in a HID report descriptor. No Vita calls; tested on a PC by test/test_media.c. */
#pragma once
#include <stdint.h>

enum { MEDIA_UP = 1, MEDIA_DOWN = 2, MEDIA_MUTE = 4 };

typedef struct {
  uint8_t id;      /* report ID; 0 when the keyboard uses none */
  uint8_t key;     /* MEDIA_... */
  uint8_t size;    /* bits of one element */
  uint8_t any;     /* 1: held when not zero; 0: when one of the elements is `value` */
  uint16_t bit;    /* of the first element, after the report ID */
  uint16_t count;  /* elements */
  uint32_t value;
} MediaField;

#define MEDIA_FIELDS 12
typedef struct {
  int count, ids; /* ids: reports start with a report ID */
  MediaField fields[MEDIA_FIELDS];
} MediaMap;

/* Returns how many fields were found: 0 when there are no volume keys here. Never reads outside `d`. */
int media_parse(MediaMap *m, const uint8_t *d, int size);
/* The keys held according to a report, or -1 if this report says nothing about them. */
int media_held(const MediaMap *m, const uint8_t *report, int size);
