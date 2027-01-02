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

/// Move the 0x7c-byte texture entry table at loc_2CA2C8 (3400 entries,
/// count at loc_2CA2C4) into a larger zero-filled table in its own BSS
/// section, and raise the capacity checks from 0xd48 to 16384 entries.
/// Entry references in the generated assembly are displacements in
/// [table-0x7c, table+0x7c): the direct form is table+field with the
/// index pre-multiplied by 0x7c in a register, and the sub-entry form is
/// table-0x7c+field with (index+1)*0x7c in a register. Below-table
/// displacements therefore only move when they are indexed; direct
/// below-table references are the globals before the table (the count, a
/// float, and their neighbours) and stay. Direct and immediate
/// references within eight entries of the base also move: the entry
/// iterator at loc_BE4A0 starts from entry 1 (loc_2CA344). The rewrite
/// inventory is checked so a changed translation fails the build rather
/// than guessing. Label definitions are left alone.
fn relocate_texture_table(main: &str, files: &mut Files) -> Result<String> {
    const TABLE: u32 = 0x2CA2C8;
    const ENTRY: u32 = 0x7c;
    const CAPACITY: u32 = 16384;
    let label = regex(r"loc_([0-9A-F]{6})\b")?;
    let indexed = regex(r"[a-z][a-z0-9]*\+$")?;
    let mut rewrites = 0usize;
    let mut kept_count = 0usize;
    let mut process = |text: &str| -> Result<String> {
        let mut output = String::with_capacity(text.len());
        for line in text.split_inclusive('\n') {
            // A definition line (`loc_2CA2C8:`) names the old table; keep it.
            if let Some(caps) = label.captures(line) {
                let addr = u32::from_str_radix(&caps[1], 16).unwrap_or(0);
                if (TABLE - ENTRY..TABLE + ENTRY * 8).contains(&addr)
                    && line[caps.get(0).unwrap().end()..].starts_with(':')
                    && caps.get(0).unwrap().start() == 0
                {
                    output.push_str(line);
                    continue;
                }
            }
            let mut last = 0;
            for caps in label.captures_iter(line) {
                let whole = caps.get(0).unwrap();
                let addr = u32::from_str_radix(&caps[1], 16).unwrap_or(0);
                // Indexed displacements are entry fields, so they stay
                // within one entry of the table base. Direct and immediate
                // references can also name a whole early entry: loc_BE4A0
                // initializes an entry iterator with loc_2CA344 (entry 1),
                // which the one-entry range missed and left pointing at
                // the old table, splitting the entry state.
                if !(TABLE - ENTRY..TABLE + ENTRY * 8).contains(&addr) {
                    continue;
                }
                let is_indexed = indexed.is_match(&line[..whole.start()]);
                if is_indexed && addr >= TABLE + ENTRY {
                    continue;
                }
                if addr < TABLE && !is_indexed {
                    // Direct below-table references are globals that sit
                    // before the table (the count at table-4, a float at
                    // table-0x60, and their neighbours), not entry fields:
                    // an entry field in this form would need the index in a
                    // register. They stay where they are.
                    kept_count += 1;
                    continue;
                }
                output.push_str(&line[last..whole.start()]);
                let offset = addr as i32 - TABLE as i32;
                if offset == 0 {
                    output.push_str("jp_tex_table");
                } else {
                    output.push_str(&format!("jp_tex_table{offset:+}"));
                }
                rewrites += 1;
                last = whole.end();
            }
            output.push_str(&line[last..]);
        }
        Ok(output)
    };
    let mut main = process(main)?;
    // The texture system clears count+table+trailing globals with one
    // memset at init (loc_E7D68) and shutdown (loc_E7E4F):
    // ebx=0x66ee4 bytes from loc_2CA2C4 through loc_3311A8. That clear
    // still covers the old table region, so relocated entries kept
    // their state and data pointers at shutdown and a second free walk
    // freed them again (invalid guest free at exit). Clear the new
    // table alongside, preserving the live registers; four native
    // pushes keep rsp 16-byte aligned at host-service jumps inside
    // the memset, and the guest call uses the guest stack.
    if main.matches("mov ebx, 0x66ee4\n").count() != 2 {
        return Err(format!(
            "Texture table clear inventory changed: {} sites",
            main.matches("mov ebx, 0x66ee4\n").count()
        ));
    }
    // Split once: replacen in a loop would match the retained original
    // line at the first site again and leave the shutdown site bare.
    let mut parts = main.splitn(3, "mov ebx, 0x66ee4\n");
    let head = parts.next().unwrap_or_default().to_owned();
    let middle = parts.next().unwrap_or_default().to_owned();
    let tail = parts.next().unwrap_or_default().to_owned();
    let clear = |site: usize| {
        format!(
            "push rax\npush rcx\npush rdx\npush rbx\n\
             mov ebx, {:#x}\nmov eax, jp_tex_table\nxor edx, edx\n\
             sub r11d, 0x4\nmov dword [r11d], jp_tex_clear_done_{site}\n\
             jmp loc_D50A9\njp_tex_clear_done_{site}:\n\
             pop rbx\npop rdx\npop rcx\npop rax\n\
             mov ebx, 0x66ee4\n",
            CAPACITY * ENTRY
        )
    };
    main = format!("{head}{}{middle}{}{tail}", clear(0), clear(1));
    for number in [1, 3, 4, 5, 6, 7] {
        let name = format!("seg{number:02}.inc");
        if let Some(bytes) = files.get(&name).cloned() {
            let text = std::str::from_utf8(&bytes)
                .map_err(|_| format!("Invalid assembly encoding in {name}"))?;
            let processed = process(text)?;
            files.insert(name, processed.into_bytes());
        }
    }
    if !(190..=240).contains(&rewrites) || !(250..=320).contains(&kept_count) {
        return Err(format!(
            "Texture table relocation inventory changed: {rewrites} rewrites, \
             {kept_count} direct below-table references kept"
        ));
    }
    for register in ["edi", "esi", "ebx"] {
        let pattern = regex(&format!(r"cmp {register},\s*0xd48\b"))?;
        if pattern.find_iter(&main).count() != 1 {
            return Err(format!(
                "Texture capacity check inventory changed: cmp {register},0xd48 x{}",
                pattern.find_iter(&main).count()
            ));
        }
        main = pattern
            .replace(&main, format!("cmp {register},{CAPACITY:#x}").as_str())
            .into_owned();
    }
    let seg06 = files
        .get_mut("seg06.inc")
        .ok_or("Missing seg06.inc for relocated texture table")?;
    // The table lives in its own BSS section appended to seg06.inc.
    // Appending resb to the data segment instead left the label past the
    // section's raw size, where the linker truncated the reservation and
    // entry writes landed in the following sections (startup crash on a
    // corrupted entry pointer). Restore dseg06 afterward for whatever
    // rgfx.asm includes next.
    seg06.extend_from_slice(
        format!(
            "\n%ifidn __OUTPUT_FORMAT__, elf64\n\
             section jptex nobits alloc write align=16\n\
             %else\n\
             section jptex bss align=16\n\
             %endif\n\
             jp_tex_table:\nresb {CAPACITY}*0x7c\n\
             %ifidn __OUTPUT_FORMAT__, elf64\n\
             section dseg06 progbits alloc noexec write align=4\n\
             %else\n\
             section dseg06 data align=4\n\
             %endif\n"
        )
        .as_bytes(),
    );
    Ok(main)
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
        // The texture table is relocated into a larger BSS table and
        // its capacity raised, so Japanese glyph pages no longer fill
        // the fixed 3400-entry table. This replaces the font-page
        // flush trigger that used to free cached pages at the BSI and
        // font loader entries; the flush history and measurements are
        // in docs/japanese-font-flush.md.
        main = relocate_texture_table(&main, &mut files)?;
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

#[cfg(test)]
mod tests {
    use super::*;

    fn synthetic_main() -> String {
        let mut main = String::from(
            "mov eax,[loc_2CA2C4]\n\
             mov ebx,loc_2CA2C8\n\
             mov dword [ebp-0x8], loc_2CA344\n\
             mov eax,[ecx+loc_2CA2F0]\n\
             mov eax,[edx+loc_2CA24C]\n\
             cmp edi,0xd48\n\
             cmp esi,0xd48\n\
             cmp ebx,0xd48\n",
        );
        main.push_str("mov ebx, 0x66ee4\nSITE_BETWEEN\nmov ebx, 0x66ee4\n");
        for _ in 0..200 {
            main.push_str("mov eax,[ecx+loc_2CA2D4]\n");
        }
        for _ in 0..280 {
            main.push_str("fcomp dword [loc_2CA268]\n");
        }
        main
    }

    #[test]
    fn relocates_texture_table_references() {
        let mut files = Files::new();
        files.insert("seg06.inc".into(), b"loc_2CA2C8:\nresb 421600\n".to_vec());
        let main = relocate_texture_table(&synthetic_main(), &mut files).unwrap();
        assert!(main.contains("mov eax,[loc_2CA2C4]"), "count stays");
        assert!(main.contains("mov ebx,jp_tex_table\n"));
        assert!(main.contains("mov dword [ebp-0x8], jp_tex_table+124"));
        assert!(main.contains("mov eax,[ecx+jp_tex_table+40]"));
        assert!(main.contains("mov eax,[edx+jp_tex_table-124]"));
        let clear0 = main.find("jp_tex_clear_done_0:").unwrap();
        let between = main.find("SITE_BETWEEN").unwrap();
        let clear1 = main.find("jp_tex_clear_done_1:").unwrap();
        assert!(clear0 < between && between < clear1);
        assert!(main.contains("cmp edi,0x4000"));
        assert!(main.contains("cmp esi,0x4000"));
        assert!(main.contains("cmp ebx,0x4000"));
        assert!(!main.contains("loc_2CA2D4"));
        let seg06 = String::from_utf8(files["seg06.inc"].clone()).unwrap();
        assert!(seg06.contains("loc_2CA2C8:\nresb 421600"));
        assert!(seg06.contains("section jptex"));
    }

    #[test]
    fn keeps_direct_globals_below_table() {
        let mut files = Files::new();
        files.insert("seg06.inc".into(), Vec::new());
        let main = synthetic_main() + "fcomp dword [loc_2CA268]\n";
        let main = relocate_texture_table(&main, &mut files).unwrap();
        assert!(main.contains("fcomp dword [loc_2CA268]"));
    }
}
