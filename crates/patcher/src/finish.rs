//! Guarded assembly changes. Startup patch documentation lives in startup.json;
//! other transforms are documented alongside their guards below.
use crate::{
    image::{Image, Result, moved_aliases, rename_moved_aliases},
    prepare::{Files, runtime_sources, text},
};
use regex::Regex;
use serde::Deserialize;

#[derive(Deserialize)]
struct Guard {
    address: u32,
    length: usize,
    sha256: String,
}
#[derive(Deserialize)]
struct Replacement {
    before: String,
    after: String,
}
#[derive(Deserialize)]
struct Hook {
    name: String,
    guards: Vec<Guard>,
    replacements: Vec<Replacement>,
}

fn regex(pattern: &str) -> Result<Regex> {
    Regex::new(pattern).map_err(|error| error.to_string())
}

/// Original: SR emits short branches and individual data bytes.
/// Replacement: let NASM select branch width and group repeated data.
/// Effect: identical data with reachable targets after instruction expansion.
/// Why: original rel8 displacements can overflow. Evidence: assembly and
/// byte comparisons of generated segment files against the reference build.
fn relax(input: &str) -> Result<String> {
    let branch = regex(r"(?m)^(j\w+) short ")?;
    let input = branch.replace_all(input, "$1 ");
    let lines: Vec<_> = input.split_inclusive('\n').collect();
    let mut compact = String::new();
    let mut cursor = 0;
    while cursor < lines.len() {
        let line = lines[cursor];
        let count = lines[cursor..]
            .iter()
            .take_while(|&&item| item == line)
            .count();
        if count > 2 && line.starts_with("db ") {
            compact.push_str(&format!("times {count} {line}"));
        } else {
            for _ in 0..count {
                compact.push_str(line);
            }
        }
        cursor += count;
    }
    let mut output = String::new();
    let mut pending = Vec::new();
    fn flush(output: &mut String, pending: &mut Vec<&str>) {
        if !pending.is_empty() {
            output.push_str("db ");
            output.push_str(&pending.join(","));
            output.push('\n');
            pending.clear();
        }
    }
    for line in compact.split_inclusive('\n') {
        if let Some(value) = line.strip_prefix("db ") {
            pending.push(value.trim());
            if pending.len() == 128 {
                flush(&mut output, &mut pending);
            }
        } else {
            flush(&mut output, &mut pending);
            output.push_str(line);
        }
    }
    flush(&mut output, &mut pending);
    Ok(output)
}

/// Original: objects 5 and 7 mix code with writable data.
/// Replacement: emit separate executable and writable sections.
/// Effect: guest stores still work without writable code. Why: hosts enforce
/// memory protections. Evidence: section flags in the generated NASM files.
fn split(input: &str, number: usize) -> Result<String> {
    let data = regex(r"^(?:(?:times \d+ )?(?:db|dw|dd|dq)|resb)\b")?;
    let mut output = String::new();
    let mut pending = String::new();
    let mut active = "code";
    for line in input.split_inclusive('\n') {
        if line.trim().is_empty()
            || line.starts_with(';')
            || line.starts_with("align ")
            || line.trim().ends_with(':')
        {
            pending.push_str(line);
            continue;
        }
        let target = if data.is_match(line) { "data" } else { "code" };
        if target != active {
            let name = if target == "data" { "dseg" } else { "cseg" };
            let elf = if target == "data" {
                "noexec write align=4"
            } else {
                "exec nowrite align=16"
            };
            output.push_str(&format!("%ifidn __OUTPUT_FORMAT__, elf64\nsection {name}{number:02} progbits alloc {elf}\n%else\nsection {name}{number:02} {target} align=4\n%endif\n"));
            active = target;
        }
        output.push_str(&pending);
        pending.clear();
        output.push_str(line);
    }
    output.push_str(&pending);
    if active != "code" {
        output.push_str(&format!("%ifidn __OUTPUT_FORMAT__, elf64\nsection cseg{number:02} progbits alloc exec nowrite align=16\n%else\nsection cseg{number:02} code align=16\n%endif\n"));
    }
    Ok(output)
}

pub fn finish(bytes: &[u8], mut files: Files) -> Result<Files> {
    let image = Image::load(bytes)?;
    for (name, value) in &mut files {
        if name.starts_with("seg") && name.ends_with(".inc") {
            *value = relax(std::str::from_utf8(value).map_err(|_| "Invalid assembly encoding")?)?
                .into_bytes();
        }
    }
    let mut sources = runtime_sources();
    // SR emits metadata-dependent declarations before translation. The native
    // declarations replace those afterward, as in the reference pipeline.
    let extern_source = crate::prepare::SOURCES
        .iter()
        .find(|(name, _)| *name == "native-metadata/extern.inc")
        .ok_or("Missing native declarations")?
        .1;
    sources.insert("extern.inc".into(), extern_source.to_vec());
    files.extend(sources);
    let mut main = text(&files, "seg02.inc")?.to_owned();
    let hooks: Vec<Hook> =
        serde_json::from_str(include_str!("startup.json")).map_err(|error| error.to_string())?;
    for hook in hooks {
        for guard in hook.guards {
            image
                .check(guard.address, guard.length, &guard.sha256)
                .map_err(|_| format!("{} original bytes changed", hook.name))?;
        }
        for patch in hook.replacements {
            let before = image.relabel(&patch.before)?;
            if main.matches(&before).count() != 1 {
                return Err(format!("{} assembly inventory changed", hook.name));
            }
            main = main.replacen(&before, &image.relabel(&patch.after)?, 1);
        }
    }
    // Original: 27 loads of the BIOS tick address 0x46c. Replacement: the
    // host clock symbol. Effect: reads follow the game's clock without a
    // low-memory mapping. Why: native hosts reserve that range. Evidence:
    // the exact instruction count below and the LLasm check in llasm.rs.
    let ticks = regex(r"(?m)^mov (dword \[ebp-0x[0-9a-f]+\]|eax|esi|edi), 0x46c$")?;
    if ticks.find_iter(&main).count() != 27 {
        return Err("BIOS tick pointer inventory changed".into());
    }
    main = ticks
        .replace_all(&main, "mov $1, rg_bios_ticks")
        .into_owned();
    if image.japanese {
        // The Japanese cave loads variable addresses as immediates (see
        // image.rs normalization). Point them at the named data labels so
        // they resolve to host addresses, like fixup-referenced pointers.
        // Guest data addresses resolve relative to final_version (loc_1A1DF3)
        // in the emitted data segment; the offsets are the guest-address
        // differences. The path template is rebuilt in writable BSS scratch
        // since its original home is in the read-only code segment. Cache
        // slots span guest 0x230200..0x234200 (variant * 512 + page index,
        // up to 4096 slots), so the buffer sits past them at 0x234a10;
        // inside that range the template stores would overwrite cached
        // font pointers with ASCII.
        for (before, after, count) in [
            ("mov ebx, 0x906a4", "mov ebx, final_version+0x5e8b1", 1),
            ("mov esi, 0x232a00", "mov esi, final_version+0x90c0d", 1),
            ("mov edx, 0x90a58", "mov edx, final_version+0x5ec65", 1),
            ("mov edi, 0x90a58", "mov edi, final_version+0x5ec65", 1),
            ("mov edx, 0xdaa68", "mov edx, final_version+0xa6c75", 2),
            ("mov edi, 0xdaa68", "mov edi, final_version+0xa6c75", 1),
            (
                "mov edi, 0x13dfda",
                "mov edi, final_version+0x92c1d\nmov dword [edi], 0x5c504a5f\nmov dword [edi+4], 0x3030414a\nmov dword [edi+8], 0x544e462e\nmov dword [edi+12], 0",
                1,
            ),
            (
                "cmp edx, [edi*4+0x13dfe7]",
                "cmp edx, [jp_font_table+edi*4]",
                1,
            ),
        ] {
            if main.matches(before).count() != count {
                return Err(format!(
                    "Japanese assembly inventory changed: {before} x{}",
                    main.matches(before).count()
                ));
            }
            main = main.replace(before, after);
        }
        // Original: the cave caches every loaded font page (5 glyph
        // textures each, use mask 0) and only flushes them when a normal
        // font loads, which area transitions and dialogue do not trigger.
        // Replacement: at the BSI loader entry (loc_E65E4, before the
        // free-run search) and at the original font loader entry
        // (loc_2822A, which the cave calls for each page load), flush the
        // cached pages through the cave wrapper loc_13DF8A when the
        // texture count (final_version+0x1284d1) is at least 2500. The
        // font entry additionally requires at least 80 pages loaded
        // since the last flush, so dialogue does not reload pages
        // constantly; the BSI entry requires only one, because an area
        // load (fast travel in particular) adds textures far faster
        // than dialogue adds pages, and gating it on 80 pages left a
        // burst unflushed when a flush had fired shortly before: the
        // table filled and the game stopped with fxtex.c "Unable to
        // open system file". The BSI entry alone does not cover bursts
        // that load pages without an area load in between, such as
        // scrolling back through the logbook after a long conversation,
        // which is what the font entry covers. A page-load counter at
        // the cave's load site suppresses repeats, so the per-file BSI
        // calls do not flush repeatedly unless a page loads in between.
        // Opening the inventory menu on the island stacks the menu
        // textures, four normal fonts and 37 Japanese menu pages on
        // the resident island set and fills the table during the menu
        // page loads themselves (measured count 3398-3400 of 3400),
        // so the font entry also flushes at a high-water tier: at
        // least 3350 entries and 4 pages since the last flush. The
        // menu pages then roll through the cache instead of
        // accumulating past the capacity. The tier must not be much
        // tighter: the count is a high-water mark that never drops,
        // so a 3200-entry, 1-page tier fired on nearly every page
        // load once reached (52,115 page reloads in one run, with
        // glyphs repeating on screen), while 3350 entries and
        // 4 pages kept the same fast-travel route at 332 reloads
        // and a normal exit. The current font is restored to the
        // saved base font first when it points at a JP page font,
        // so it never dangles
        // into freed memory. Counters live in BSS scratch past the
        // font-page cache slots and the path buffer (guest 0x234a40
        // onward, final_version+0x92c4d): +0x00 page loads, +0x04 page
        // count at last flush, +0x08 reentrancy flag, +0x20 texture
        // count at the last flush (growth gate below). Native pushes
        // total 96 bytes, keeping rsp 16-byte aligned at host-service
        // jumps inside the flush.
        // The high-water tier also needs a growth gate. Instrumented
        // trial builds measured the tier running away: on the
        // town-gate to Arkay-temple route, opening the Escape menu
        // stacked the count from 2500 to 3351, one entry past the
        // tier threshold, and because the count is a high-water mark
        // that never drops, the 3350/4 tier then fired every 4 page
        // loads for the rest of the run (49,554 high-water flushes
        // and 198,304 page opens, 165 unique, in about 295 seconds,
        // with no small-alloc failures and no normal-tier flushes),
        // freeing glyph pages mid-string and breaking the dialogue
        // text. Raising the threshold cannot fix this: any route
        // that crosses the new threshold by one entry runs away the
        // same way. The gate therefore also requires the texture
        // count to have grown by more than 16 entries since the
        // last flush (four pages are 20 entries, so a real stack-up
        // still fires), recorded at +0x20 by every entry (BSI,
        // high-water and normal) with the count just before its
        // flush. While the count is stable, page loads reuse the
        // holes a flush freed and the tier stays quiet. The initial
        // recorded count is 0, so the first high-water flush passes
        // the gate naturally; the comparison is signed, so a count
        // below the recorded one (not expected for a high-water
        // mark) cannot pass either, and the next flush at any entry
        // re-records the then-current count. The normal tier and
        // the BSI entry are otherwise unchanged. With the gate, the
        // temple route flushed once at the high-water tier and
        // twice at the normal tier over 373 page opens, and the
        // bookstore route stayed at 3211 entries with no high-water
        // flush over 319 page opens, both with no broken glyphs.
        // Effect: glyph pages stop accumulating against the fixed
        // 3400-entry texture table; they reload on demand after a flush.
        // The thresholds keep the flush rare enough that dialogue does
        // not reload pages constantly, while still freeing glyph
        // entries before area textures fill the table. The call must
        // go through the wrapper, not the flush body loc_13DFB0
        // directly: the body computes the slot-table start as
        // esi-0x2800, and esi is only set by loc_13DED1, which the
        // wrapper calls after saving the guest registers.
        // Background and measurements: docs/japanese-font-flush.md.
        let slot = |offset: u32| format!("final_version+{:#x}", 0x92c4d + offset);
        let flush_check = |label: &str,
                           prefix: &str,
                           page_threshold: u32,
                           count_threshold: u32,
                           growth_gate: bool| {
            let gate = if growth_gate {
                format!(
                    "mov eax, [final_version+0x1284d1]\nsub eax, [{last_count_addr}]\n\
                     cmp eax, 16\njle {prefix}_done\n",
                    last_count_addr = slot(0x20),
                )
            } else {
                String::new()
            };
            format!(
                "{label}:\npushfq\npush rax\npush rbx\npush rcx\npush rdx\n\
                 push rsi\npush rdi\npush rbp\npush r8\npush r9\npush r10\nsub rsp, 0x8\n\
                 cmp dword [final_version+0x92c55], 0x0\njne {prefix}_done\n\
                 mov eax, [final_version+0x92c4d]\nsub eax, [final_version+0x92c51]\n\
                 cmp eax, {page_threshold}\njb {prefix}_done\n\
                 cmp dword [final_version+0x1284d1], {count_threshold}\njb {prefix}_done\n\
                 {gate}\
                 mov dword [final_version+0x92c55], 0x1\n\
                 mov eax, [final_version+0x1284d1]\nmov [{last_count_addr}], eax\n\
                 mov eax, [final_version+0x92c4d]\nmov [final_version+0x92c51], eax\n\
                 mov eax, [final_version+0x5e8b1]\ntest eax, eax\nje {prefix}_call\n\
                 cmp dword [eax+0x14], 0x4750504a\njne {prefix}_call\n\
                 mov eax, [final_version+0x90c0d]\nmov [final_version+0x5e8b1], eax\n\
                 {prefix}_call:\nsub r11d, 0x4\nmov dword [r11d], {prefix}_ret\n\
                 jmp loc_13DF8A\n{prefix}_ret:\nmov dword [final_version+0x92c55], 0x0\n\
                 {prefix}_done:\nadd rsp, 0x8\n\
                 pop r10\npop r9\npop r8\npop rbp\npop rdi\npop rsi\npop rdx\n\
                 pop rcx\npop rbx\npop rax\npopfq\n",
                last_count_addr = slot(0x20),
            )
        };
        for (before, after) in [
            (
                "jnz loc_13DF82\n".to_owned(),
                "jnz loc_13DF82\ninc dword [final_version+0x92c4d]\n".to_owned(),
            ),
            (
                "loc_E65E4:\n".to_owned(),
                flush_check("loc_E65E4", "jp_area_flush", 1, 2500, false),
            ),
            (
                "loc_2822A:\n".to_owned(),
                flush_check("loc_2822A", "jp_font_flush_hi", 4, 3350, true)
                    + &flush_check("jp_font_flush_entry", "jp_font_flush", 80, 2500, false),
            ),
        ] {
            if main.matches(&before).count() != 1 {
                return Err(format!(
                    "Japanese flush inventory changed: {before:?} x{}",
                    main.matches(&before).count()
                ));
            }
            main = main.replacen(&before, &after, 1);
        }
    }
    let raw_data = regex(r"(?m)^(?:db|dw|dd) ")?;
    for address in [0xd933c, 0xd93cc, 0xd945c, 0xd94ec, 0xd9578, 0xd9604] {
        let label = format!("loc_{:X}:\n", image.address(address)?);
        if main.matches(&label).count() != 1 {
            return Err(format!("Missing clipping helper {address:#x}"));
        }
        let body = main
            .split_once(&label)
            .and_then(|(_, rest)| rest.split_once("\nRET"))
            .map(|(body, _)| body)
            .ok_or("Missing clipping return")?;
        if raw_data.is_match(body)
            || !body.contains("sub r11d, 0x4")
            || !body.contains(&image.relabel("CALL loc_D92D0")?)
        {
            return Err(format!("Untranslated clipping helper {address:#x}"));
        }
    }
    for (address, end, target) in [
        (0xf1f80, 0xf1ff0, "host_audio_sample_pan"),
        (0xf2010, 0xf2090, "host_audio_stream_release"),
        (0xf2090, 0xf20c0, "host_audio_sample_end"),
        (0xf20c0, 0xf22b0, "host_audio_stream_allocate"),
        (0xf22b0, 0xf2340, "host_audio_sample_type"),
        (0xf2340, 0xf2390, "loc_F2390"),
        (0xf2390, 0xf24a0, "host_audio_stream_load"),
    ] {
        let start = format!("loc_{:X}:\n", image.address(address)?);
        let end = format!("loc_{:X}:\n", image.address(end)?);
        let target = image.relabel(target)?;
        if main.matches(&start).count() != 1 || main.matches(&end).count() != 1 {
            return Err("Smacker callback inventory changed".into());
        }
        let body = main
            .split_once(&start)
            .and_then(|(_, rest)| rest.split_once(&end))
            .and_then(|(body, _)| body.rsplit_once("\nRET"))
            .map(|(body, _)| body)
            .ok_or("Missing Smacker callback return")?;
        if raw_data.is_match(body)
            || !body.contains("r11d")
            || !body.contains(&format!("CALL {target}"))
        {
            return Err(format!(
                "Smacker callback translation failed at {address:#x}"
            ));
        }
    }
    let mut declarations = String::new();
    for index in 0..124 {
        declarations.push_str(&format!("extern host_glide_{index}\n"));
    }
    declarations
        .push_str("extern rg_bios_ticks\nextern host_startup_clock_pace\nextern rg_load_save\n");
    // Original: each function label occurs once. Replacement: call a trace
    // service on entry. Effect: preserve guest registers and record progress.
    // Why: probes need to observe startup, audio and movies. Evidence:
    // runtime/call_trace.inc and the high-bit services in runtime/host/lib.rs.
    let mut traces = String::new();
    for address in [
        0x1115c2, 0x113c04, 0x113c63, 0x113cad, 0xf1cde, 0x129dc4, 0x119b86, 0x133707, 0x11fd96,
        0x1303d4, 0x130c8b, 0x110826, 0xc7f20, 0xf976c, 0xc80f8, 0x20000, 0x20095, 0x98673,
        0x138b82, 0x2bd78, 0xd92d0,
    ] {
        // The trace service keeps the reference address so logs read the same for every build.
        let label = format!("loc_{:X}:", image.address(address)?);
        if main.matches(&label).count() != 1 {
            return Err(format!("Missing native trace root {label}"));
        }
        main = main.replacen(&label, &format!("{label}\nCALL trace_{address:X}"), 1);
        declarations.push_str(&format!("extern trace_{address:X}\n"));
        traces.push_str(&format!(
            "HOST_SERVICE trace_{address:X}, {}\n",
            0x80000000u32 | address
        ));
    }
    files.insert("seg02.inc".into(), main.into_bytes());
    files
        .entry("extern.inc".into())
        .or_default()
        .extend_from_slice(declarations.as_bytes());
    files.insert("native_traces.inc".into(), traces.into_bytes());
    for number in [5, 7] {
        let name = format!("seg{number:02}.inc");
        let output = split(text(&files, &name)?, number)?;
        files.insert(name, output.into_bytes());
    }
    for name in ["call_trace.inc", "image_variant.inc", "font_metric.inc"] {
        let value = files.get(name).ok_or("Missing macro source")?.clone();
        files
            .entry("macros.inc".into())
            .or_default()
            .extend_from_slice(&value);
    }
    files.remove("RGFX.EXE");
    // Build 5.0: give exported names that moved their reference-image names again.
    let moved = moved_aliases(image.build)?;
    if !moved.is_empty() {
        for (name, bytes) in &mut files {
            if name.starts_with("seg") && name.ends_with(".inc") || name == "rgfx.asm" {
                let text = std::str::from_utf8(bytes).map_err(|_| "Invalid assembly encoding")?;
                *bytes = rename_moved_aliases(&moved, text)?.into_bytes();
            }
        }
    }
    Ok(files)
}
