# Fork-only native replacements.
#
# Upstream keeps every replacement in metadata/shared, with a native and an
# LLasm form and a build 5.0 address for each site. The guards below have
# neither yet: the first was written for the Japanese build, whose font
# glyph textures fill the texture table, and aligning either for LLasm and
# for the build 5.0 demo executable still needs doing (the demo executable
# is not at hand in this fork). Until then they stay in this native-only
# table and prepare.rs applies them only to the reference image, so build
# 5.0 inputs translate exactly as upstream and the LLasm backend is
# unchanged.

# == Texture table capacity: small-texture allocator and eviction scan
# Original: the small-texture allocator at loc_E6C52 searches the 0x7c-byte
# entry table at 0x15a2c8 for a free slot (index in ESI), then at loc_E6CA5
# raises the high-water count at 0x15a2c4 when ESI reaches it, with no
# capacity check. The table holds 0xd48 (3400) entries; the other allocator
# enforces that limit at loc_E6820. Entry 3400 overlaps the globals right
# after the table (0x1c11a8..), so its bucket field at +0xc is the live
# texture-size total at 0x1c11b4. The eviction scan at loc_E813E then walks
# to the raised count and, for that entry, uses the total as a bucket index
# into an 18-entry stack array at loc_E831E, writing far past the stack.
# Replacement: the allocator returns its existing -1 failure (loc_E6ECA)
# when the free index reaches 0xd48, otherwise the original count update;
# the eviction scan also stops at 0xd48 entries. The count is addressed as
# final_version+0x1284d1, its host data-segment offset (cf. finish.rs).
# Effect: a full texture table fails one small allocation instead of
# overwriting the globals after the table and faulting in the eviction scan.
# Why: Japanese font glyph textures fill the table in ordinary play; in DOS
# the overflow corrupted adjacent data silently, while natively the
# eviction scan's stack write faults.
# Evidence: crash log 2026-12-30 (host_pc in loc_E831E, ebx=0xd48,
# edx=0x8058, write at guest stack +0x8060, after OPEN jp.rtx and
# _JP\JBEH.FNT); earlier Japanese-build crashes at the same instruction
# with ebx=0xd48.
# sha256: 040df060e6596cf94958da9d9db4c721e33a00272c6be856f66ec112d8da63ec
loc_E6CA5,18,cmp esi,0xd48|jae loc_E6ECA|mov eax,[final_version+0x1284d1]|cmp eax,esi|jne jp_tex_alloc_next|lea ebx,[eax+1]|mov [final_version+0x1284d1],ebx
# sha256: cc4e2041ce1373fb797eb9d75e03d4fb37607ec2ae1eaf68df23d8393273de45
loc_E813E,14,mov edx,[final_version+0x1284d1]|inc ebx|add eax,0x7c|cmp ebx,0xd48|jae loc_E814C|cmp ebx,edx|jl jp_tex_scan_next

# == Dialogue-slot sweep called with a sample index instead of an actor
# Original: loc_9BAE6 walks the 0x12c-byte dialogue slots (count at
# 0x86614, base at 0x86634) and, for each slot whose id word at +0x12a
# equals the word at [argument+0x12] and whose active word at +0x124 is 1,
# clears the slot through loc_9C2EC. Its only callers (loc_4906B,
# loc_4921F, loc_4941F) pass loc_16000C, which holds a sample index: it is
# stored from an actor field shifted right 16 (for example loc_490EE) and
# the same value goes to the sample-end routine at loc_C93A0, which takes
# an index in 0..16. So the sweep dereferences a small integer, comparing
# slot ids against the word at index+0x12.
# Replacement: when the argument is below 0x10000, skip the comparison and
# continue with the next slot (loc_9BB4A); otherwise the original compare.
# No guest object sits below 0x10000, so no actor pointer is skipped.
# Effect: ending a dialogue line because the speaker is out of range no
# longer faults, and no slot is cleared by the sweep. A pointer argument,
# if one ever occurs, is swept exactly as before.
# Why: DOS4GW lets the read at index+0x12 land in the interrupt table, so
# the comparison ran against a low-memory word; a native process faults.
# That word has not been measured, so clearing nothing is the conservative
# choice, as with the shape-radius guard at loc_BCB2D.
# Evidence: crash log 2027-01-02, right after the Dwarven Mechanical Giant
# movie: fault reading address 0x13 with EAX=1 at the compare in
# loc_9BAE6, called from loc_4906B after the sample-end call in the same
# routine. The three call sites above are the only direct calls to
# loc_9BAE6 in the image.
# sha256: 7f0f1022b759e0288a2432613f523dce405d67cfc744244cbf79d3ac918e646c
loc_9BB28,7,mov eax,[ebp-8]|cmp eax,0x10000|jb loc_9BB4A|cmp dx,[eax+0x12]
