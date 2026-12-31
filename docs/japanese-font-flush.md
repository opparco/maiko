# Japanese font page flushing

The Japanese version of Redguard renders dialogue through an added code cave.
Text uses a custom two-byte encoding. For each character, the cave resolves a
font page and glyph number, loads the page file (`_JP\J*.FNT`) through the
original font loader on a cache miss, and swaps the current font pointer so
the original drawing code renders the glyph. The patch's encoding, page
format and Maiko's handling of the patched executable are described in
[Japanese patch support](japanese-patch.md).

## Why pages accumulate

Each loaded page allocates one texture-table entry per glyph, five entries per
page. Glyph entries carry use mask 0, so the area-exit cleanup that frees area
textures never frees them. The cave provides a flush that frees every cached
page through the original font-free path, but its built-in triggers are
loading a normal font, freeing all fonts, and one screen transition. Ordinary
dialogue and area transitions do not trigger it, so pages accumulate for as
long as play continues.

The texture table has a fixed capacity of 3400 entries, shared with area (BSI)
textures. As glyph pages occupy more of the table, BSI loads have less room,
especially because BSI allocation appends frame runs at the end of the table
when no contiguous free run exists.

## What was measured

Instrumented trial builds counted texture entries, page loads, flushes, and
BSI allocation ends during play.

- Without an added flush trigger, about nine and a half minutes of town
  dialogue and area transitions loaded 287 font pages and reached 3390
  texture entries. The game then failed a BSI load with
  `fxtex.c` "Unable to open system file" (errno 6).
- Flushes during that run happened only during startup. None happened during
  dialogue or area transitions.
- With the added trigger described below, a run of about 23 minutes loaded
  1086 pages, flushed 35 times, and stayed at or below 3167 entries, ending
  with a normal exit.

Two trial-build faults are worth recording because they shaped the final
implementation. Host-service jumps require 16-byte stack alignment at entry;
instrumentation paths that were off by eight bytes faulted immediately. And
the cave flush must be called through its wrapper (`loc_13DF8A`), not the
flush body (`loc_13DFB0`) directly: the body derives the slot-table start
from a register that only the wrapper's setup path initializes.

## The added trigger

At the BSI loader entry, before the free-run search, the patch flushes cached
font pages when at least 80 pages have loaded since the last flush and the
texture count is at least 2500. A page-load counter suppresses repeats, so
the many per-file BSI calls in one area load do not flush repeatedly. Before
flushing, the current font pointer is restored to the saved base font when it
points at a Japanese page font, so it never dangles into freed memory. Pages
reload on demand the next time dialogue needs them.

This trigger is specific to the Japanese image. The separate texture-table
capacity guards in the small allocator and the residency scan apply to the
original code generally. Build 5.0 and the macOS LLasm backend do not
currently carry the flush trigger.
