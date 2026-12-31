# Japanese patch support

This fork accepts `RGFX_JP.EXE`, the executable created by
[ToNE0555's Redguard-JP-Patch v1.0](https://github.com/ToNE0555/Redguard-JP-Patch)
for the GOG release, in addition to the original `RGFX.EXE` builds. The
patch's data files stay in the game folder; Maiko does not include or
redistribute them.

This document describes how the patch represents Japanese text and what
Maiko has to do to translate the patched executable. The texture-table
pressure created by Japanese glyph pages, and the extra flush trigger
this fork adds for it, are covered separately in
[Japanese font page flushing](japanese-font-flush.md).

## Why glyph paging

The original `.FNT` format is a one-byte, indexed bitmap-font format.
Glyph records are stored sequentially, the runtime clamps the glyph count
to 256, and the shipped fonts start at codepoint 32. That is enough for
the original Latin text, but not for Japanese. See the
[Redguard Preservation FNT reference](https://michidk.github.io/redguard-preservation/formats/FNT.html).

The patch therefore does not put Japanese into one large font. It keeps
the original renderer and font loader, and turns each Japanese character
into a two-byte code that selects:

1. one of five base-font variants;
2. one small font page; and
3. one of four glyph slots in that page.

## Patch shape

The patch targets the GOG release's build 1.0 `RGFX.EXE`. Its installer
checks the executable's size and SHA-256 and stops without writing if
they differ. The Steam release is outside its supported target.

Original files are not modified. Installation creates separate files:

| File | Contents |
| --- | --- |
| `RGFX_JP.EXE` | Patched copy of `RGFX.EXE` |
| `JP.RTX` | Translated dialogue, subtitles and logbook text |
| `MJP.INI` | Translated menu and movie-subtitle text |
| `SYSJP.INI` | Copy of `SYSTEM.INI` pointing at `JP.RTX` |
| `_jp/J*.FNT` | Japanese glyph pages |

The patch credits planning, testing and supervision to ToNE
(@tone0555), and translation and patch construction to Claude. Japanese
glyphs are derived from the 16-dot Shinonome font. Palettes are copied at
install time from the player's own original font files, so the same page
can match each base font's colours.

## Character encoding

Japanese text uses a patch-specific two-byte encoding, not Shift_JIS.
For lead byte `L` and trail byte `T`:

```text
page = ((L - 0x81) & 0xfc) * 16 + (T - 0xc0)
slot = ((L - 0x81) % 4) + 1
```

The shipped character map contains 1,663 Japanese characters. Pages
0-415 provide 1,664 slots, so one slot remains unused. Consecutive
entries in the character map are grouped four at a time into one page.

Ordinary one-byte text still passes through the original path. The
patch's character hook only intervenes for its two-byte codes.

## Page fonts

There are five variants, corresponding to these original base fonts:

| Variant | Original font |
| --- | --- |
| A | `ARIALSM.FNT` |
| B | `REDSEL.FNT` |
| C | `REDNORM.FNT` |
| D | `REDRED.FNT` |
| E | `FONTNORM.FNT` |

Each variant has 416 page files, for 2,080 `J*.FNT` files in total. A
page file is still an ordinary chunked `.FNT` container (`FNHD`, `BPAL`,
`FBMP`, `END `), with two patch-specific markers:

- the `FNHD` description begins with `JPPG`; and
- `character_count` is 5: one disabled record followed by four enabled
  16x16 glyph records.

The disabled first record matters for capacity accounting. A page
carries four drawable Japanese glyphs, in slots 1-4, but loading it
allocates five texture-table entries: the original loader walks all
five records in `character_count`, including the disabled slot 0.

Slot 0 is an index-alignment dummy. Each page's `character_start` is
one below the first lead byte in its group (128 for lead bytes
0x81-0x84, 132 for 0x85-0x88, and so on), and the cave returns
`lead - character_start` as the glyph index. Japanese glyphs therefore
land in slots 1-4, keeping them out of slot 0, the original fonts'
space slot. Slot 0 corresponds to a lead value the encoding never
emits, so it is disabled and empty.

## Runtime hooks in the patched executable

The patched executable contains a small code cave in the slack after the
original code object. Its hooks:

- intercept character processing and swap the current font to the
  required Japanese page;
- flush cached Japanese pages when an ordinary font finishes loading;
- flush them at the start of the close-all-fonts path;
- flush them on a screen/state transition path; and
- flush them on a heap-initialisation path.

Page loading itself uses the original font loader. The cave caches font
object pointers in 2,560 slots (`variant * 512 + page`). There is no
per-page eviction: release happens by flushing all cached Japanese
pages.

The patch also adjusts the logbook layout: line height changes from 12
to 17, and wrap width from 65 to 48 bytes.

## What Maiko changes

Maiko recognises `RGFX_JP.EXE` by SHA-256 as the reference build with
the Japanese patch applied. Translating it needs three adjustments,
implemented in `crates/patcher/src/image.rs`,
`crates/patcher/src/prepare.rs` and `crates/patcher/src/finish.rs`:

- The code object is extended to the page boundary so the translator
  includes the cave bytes that sit past its original virtual size.
- The cave's DOS assumptions are restated as equivalent bytes the
  translator understands. Its call/pop position-independent base and
  its reads of instruction operands become guest-address immediates,
  which the translator then rewrites to host data addresses. In
  particular, the cave derives its font-page cache base by adding a
  constant to a variable's address; in the translated image the
  variable and the cache live in different data segments, so that
  arithmetic would land inside unrelated game data. The cache address
  is loaded directly instead.
- The cave's font-page table is named and marked as data so the
  translator does not interpret it as code, and the page-path template
  is rebuilt in writable scratch space because its original home is in
  the read-only code segment.

On top of that, the fork adds the conditional font-page flush described
in [Japanese font page flushing](japanese-font-flush.md), plus
texture-table capacity guards in the original allocator paths.

## Compatibility notes

- Japanese support is tied to the exact patched build 1.0 image. The
  texture-table guard and the added flush trigger currently apply to
  the native backend; build 5.0 inputs and the macOS LLasm backend do
  not carry them.
- Existing save data is shared with the English game. Old logbook text
  stored in a save or in `LOGBOOK.TXT` can remain English, or become
  garbled after a patch update.
- Images with Japanese text baked into artwork, and the loading-screen
  text, remain in English in the patch itself.

## Open questions

- Which original call sites correspond exactly to the transition and
  heap-initialisation flush hooks?
- Can texture owner keys collide between Japanese pages after the font
  name is truncated to six characters?
- Could a future patch reuse slot 0 for a fifth glyph per page, or
  does the original text path's space handling make glyph index 0
  unsafe for a drawable character? Saving the fifth texture entry per
  page depends on that answer.
