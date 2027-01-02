# Japanese font page flushing

The Japanese version of Redguard renders dialogue through an added code cave.
Text uses a custom two-byte encoding. For each character, the cave resolves a
font page and glyph number, loads the page file (`_JP\J*.FNT`) through the
original font loader on a cache miss, and swaps the current font pointer so
the original drawing code renders the glyph. The patch's encoding, page
format and Maiko's handling of the patched executable are described in
[Japanese patch support](japanese-patch.md).

The starting point is that the texture pool has no slack for Japanese
glyphs. Glyph pages compete with area and menu textures for the same
entries in the fixed 3400-entry table. The first countermeasure was
flushing cached pages and reloading them on demand, described below. It
has since been replaced by relocating the texture table into a larger
16384-entry BSS table (see "Relocating the table"), and the flush trigger
is retired.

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
font pages when the texture count is at least 2500 and at least one page has
loaded since the last flush. A page-load counter suppresses repeats, so the
many per-file BSI calls in one area load do not flush repeatedly unless a
page loads in between. Before flushing, the current font pointer is restored
to the saved base font when it points at a Japanese page font, so it never
dangles into freed memory. Pages reload on demand the next time dialogue
needs them.

The BSI entry alone does not cover bursts that load pages without an area
load in between. Scrolling back through the logbook after a long
conversation filled the table that way and stopped the game with the same
`fxtex.c` "Unable to open system file" error, so a conditional flush also
runs at the original font loader entry, which the cave calls for each page
load. That entry additionally requires at least 80 pages loaded since the
last flush, so dialogue does not reload pages constantly; page bursts add
five entries at a time, so the count cannot run away between checks the way
an area load can. A logbook redraw after a flush reloads the pages it still
needs.

The BSI entry originally required 80 pages as well. That left a fast-travel
area load unflushed when a flush had fired shortly before it: in the
observed run the flush fired during a conversation (page loads after it were
repeats of pages loaded minutes earlier), only 39 further pages loaded
before the feather fast travel, and the destination load filled the table
and stopped the game with the same `fxtex.c` error. Area loads add textures
far faster than dialogue adds pages, so the BSI entry now requires only one page
since the last flush.

That still left the inventory menu. On the island the resident set sits at
a texture count of 2500, and opening the menu stacks the menu textures
(+94), four normal fonts (+208 each) and 37 Japanese menu pages (+185) on
top of it, reaching 3398-3400 of the 3400-entry capacity: the failing
allocation was a Japanese menu page load itself, before any feather use,
and the screen was already broken when the menu opened. The font loader
entry therefore also flushes at a high-water tier, so menu pages roll
through the cache instead of accumulating past the capacity. The first
tier, at least 3300 entries and 8 pages since the last flush, still left
one route exposed: skipping the bookstore on the way to a feather fast
travel meant fewer dialogue pages, the menu after arrival loaded only
6 new pages, the tier never fired, and the game stopped with the same
`fxtex.c` error. Tightening the tier to 3200 entries and 1 page overshot
the other way. The count is a high-water mark that never drops, so once
3200 was reached the flush fired on nearly every page load: one run
reloaded pages 52,115 times and glyphs repeated on screen
(「カナーの羽」 shown as 「カナーの羽羽」). The settled tier is
3350 entries and 4 pages. On the bookstore-free fast-travel route it
kept page reloads at 332 (79 unique pages) with a normal exit, where
the 3300/8 tier had stopped at 285 reloads.

The settled tier still had a runaway mode, found when dialogue glyphs
started breaking at the Arkay temple without a crash. Instrumented trial
builds measured it: on the town-gate to temple route, saving from the
Escape menu just before entering stacked the count from 2500 to 3351, one
entry past the tier threshold. Because the count is a high-water mark
that never drops, the 3350/4 condition then stayed true for the rest of
the run and the flush fired every 4 page loads, freeing glyph pages
mid-string: 49,554 high-water flushes and 198,304 page opens (165
unique) in about 295 seconds, with no small-alloc failures and no
normal-tier flushes. The temple interior itself added nothing; the
runaway had started at the menu save before entry. Raising the
threshold cannot fix this, since any route that crosses the new
threshold by one entry runs away the same way, and where the menu
stack-up lands is route-dependent: the same save-then-enter pattern at
the bookstore stopped at 3211 entries, short of the tier.

The high-water tier therefore also requires growth: the texture count
must have grown by more than 16 entries since the last flush. Every
entry (BSI, high-water and normal) records the count just before its
flush in the BSS scratch, and the tier compares against that record
with a signed comparison. Four pages are 20 entries, so a real menu
stack-up still fires; while the count is stable, page loads reuse the
holes a flush freed and the tier stays quiet. The initial record is 0,
so the first high-water flush passes naturally. The normal tier
(2500 entries, 80 pages) and the BSI entry (2500 entries, 1 page) are
unchanged. Measured with the gate on the reporting machine: the temple
route flushed once at the high-water tier, during the menu stack-up,
and twice at the normal tier during the conversation, over 373 page
opens (162 unique); the bookstore conversation without a menu never
reached even the 2500-entry condition over 197 page opens (159 unique),
so the special vocabulary alone does not stack the table; and the
bookstore route with a menu save stopped at 3211 entries with no
high-water flush and three normal-tier flushes over 319 page opens
(156 unique). No glyphs broke in any of the three runs.

This trigger is specific to the Japanese image. The separate texture-table
capacity guards in the small allocator and the residency scan apply to the
original code generally. Build 5.0 and the macOS LLasm backend do not
currently carry the flush trigger.

## Instrumenting a trial build

The measurements above came from trial builds with temporary counters and
`DBG` log lines, added as an uncommitted patch on top of current `main` and
removed after the run. Do not revive a long-lived debug branch for this: the
flush code moves, and a stale instrumentation branch ends up carrying its own
old flush implementation alongside the counters. The notes below are what a
fresh instrumentation patch needs.

Hooks are text replacements on the generated assembly in
`crates/patcher/src/finish.rs`, because the cave sites exist only in the
Japanese image and cannot go into the native replacement table without
breaking its hash check on the reference image. Useful counting sites, all
reference-image addresses:

- `loc_E6CA5`: small-allocator calls.
- `loc_E6820`: BSI calls; the allocation end is
  `([r11d+0x438] >> 16) + edi`, so the maximum end can be tracked here.
- `loc_E7EB0`: free calls.
- `loc_13DFB0`: cave flush body entry.
- The page-load site at `jnz loc_13DF82`, where the production page-load
  counter already increments.

The texture count itself is `final_version+0x1284d1`.

Counters live in the BSS scratch past the font-page cache slots and the path
buffer, guest `0x234a40` onward, addressed as `final_version+0x92c4d`. That
range is zero-filled and unused by the original code, which is also why the
production flush state sits there: `+0x00` page loads, `+0x04` page count at
the last flush, `+0x08` reentrancy flag, `+0x20` texture count at the last
flush. Historical debug layouts reused the same offsets with different
meanings (`+0x00` small-alloc calls, `+0x04` BSI calls, `+0x08` BSI maximum
end, `+0x0c` flush calls, `+0x10` page loads, `+0x14` free calls, `+0x18`
maximum count seen, `+0x1c` last threshold printed, `+0x20` print reentrancy
flag), so a new instrumentation patch must assign its fields clear of the
production slots, for example from `+0x24` onward, rather than copying an old
layout wholesale. In particular `+0x20` is production state now, not a free
debug flag.

Output goes through `host_debug_char`, which writes to stderr and therefore
into the session log file. It is a host service entry: the character goes in
`eax`, and it returns by popping the return address from the guest stack
(`r11d`), like every translated call, so each call pushes its return label
first:

```asm
sub r11d, 0x4
mov dword [r11d], return_label
jmp host_debug_char
return_label:
```

The stub executes `fxsave64 [rsp+0x20]`, which requires 16-byte `rsp`
alignment at the jump. Guest code runs with `rsp % 16 == 0` and translated
code never touches `rsp`, so the alignment at any debug jump is decided
entirely by the instrumentation's own native pushes and call return
addresses along that path: count them per path, and pad with `sub rsp, 0x8`
where the total is odd. This is not theoretical. The first two instrumented
builds crashed at startup in the `fxsave64` (log `host_pc` in the stub,
`eax=0xa`, `ebp='F'`) because the print path left `rsp % 16 == 8`; after that
was padded, the BSI hook path still carried its own 8-byte skew and faulted
the same way when loading a save. A print routine with 11 pushes plus
`sub rsp, 0x8` (96 bytes total) keeps its inner jumps aligned. Because an
alignment fault only fires on paths actually taken, smoke-test a trial build
through startup, the first print, and a save load before handing it over.

A workable log format is one hex line per event, for example
`DBG P cnt=0abc max=0abc sm=00001234 bsi=00000123 bend=0abc fl=00000002
pg=000000f2 fr=00001234`, with an event letter distinguishing page loads,
flushes and threshold crossings (1000/2000/3000/3300/3390, by count or BSI
end). Later trials instead printed one line per flush tier; the format is
trial-local, but keep the raw counters in the line so runs stay comparable.

## Relocating the table

The flush trigger managed the symptom; the table itself is the constraint.
The patcher now rewrites entry references in the generated assembly to a
new 16384-entry table (`jp_tex_table`, its own BSS section) and raises the
three capacity checks from 0xd48. Entry references are displacements in
[table-0x7c, table+0x7c) with the index pre-multiplied by the 0x7c entry
size; below-table displacements move only when indexed, because direct
below-table references are the globals before the table (the count at
loc_2CA2C4 stays). Direct and immediate references within eight entries of
the base also move: the entry iterator at loc_BE4A0 starts from entry 1
(loc_2CA344), and missing it split entry state between the tables and
crashed at startup. The rewrite inventory (210 rewrites, 284 direct
below-table references kept) is asserted so a changed translation fails
the build instead of guessing.

Two more sites needed care. The table must live in its own BSS section:
appending the reservation to the data segment left the label past the
section's raw size, where the linker truncated it. And the texture system
clears count+table+trailing globals with one 0x66ee4-byte memset from
loc_2CA2C4 at init and shutdown; that clear still covers only the old
table region, so the patcher clears `jp_tex_table` alongside both
memsets. Without it, relocated entries kept their state and data pointers
at shutdown and a second free walk freed them again (invalid guest free
at exit, found with `RG_TRACE_ALLOC`).

With the flush trigger disabled, the temple conversation, bookstore menu
save, fast travel after buying the Feather of Kana, and logbook
scroll-back routes all pass and exit cleanly, so the flush trigger is
retired rather than kept as a safety valve. The cave's own flush remains
reachable through its built-in triggers (normal font load, freeing all
fonts, one screen transition).
