# Auto Assembler compatibility

The Rust frontend supports the following bounded subset of CE syntax. AsmTK
`1261a46fabb0b353be1f52ff77b0245aa9c170f4` and AsmJit
`c5e044a02494a0f01c2399940b7cd50e59880d67` are statically embedded. The native bridge
only produces bytes; it contains no JIT allocator. Builds require MSVC C++20 and
CMake >= 3.31; runtime execution requires no compiler or external assembler.

| Construct | Behavior |
| --- | --- |
| `[ENABLE]`, `[DISABLE]` | Common preamble applies to either section; source line positions are retained |
| `[32-BIT]`, `[64-BIT]` | Paired `[/32-BIT]` / `[/64-BIT]` blocks select the target pointer width before dependency reads or Lua; nesting is bounded to 32, blocks cannot cross files or sections |
| `define`, `label` | Token expansion, declared forward labels, duplicate/cycle errors |
| `struct Name` / `endstruct` (`ends`) | Field labels, `db/dw/dd/dq ?`, consecutive placeholders, decimal `resb/resw/resd/resq` counts; generates `Name.Field`, `Name_size`, and unique field aliases without allocating or writing memory. Ambiguous short names require qualification; duplicate fields, existing-symbol collisions and overflow fail explicitly. |
| `alloc(name,size[,near])` | Decimal size by default, x86 bounds, bounded x64 rel32-near allocation |
| `globalalloc(name,size[,near])` | Session pool; same name/size reuses the address, first allocation registers a symbol; near only affects first placement |
| `dealloc` | Owned allocations only; release occurs after patch withdrawal |
| `registersymbol`, `unregistersymbol` | Ownership checks; registering managed globals is idempotent, unregistering hides without freeing |
| `assert` | Exact/nibble-wildcard byte-pattern check before existing writes |
| `aobscan`, `aobscanmodule`, `aobscanregion` | Existing scanner, first ascending address, no-match/incomplete failures |
| `readmem` | Raw byte copy; copied instructions are never implicitly relocated |
| `reassemble(address)` | One cached decoded instruction, preserved relative targets, stable near jmp/jcc, source-byte guard before commit |
| `align boundary [fill]`, `align(boundary[,fill])` | Hex defaults, zero fill, low-eight-bit explicit fill, any positive boundary, no output when already aligned |
| `include(path)` | Static literal path, optional quotes and `.cea`, nested pure AA fragments, saved ENABLE/DISABLE dependencies |
| `fullaccess` | Save original protection, keep RWX until disable, then restore |
| `db`, `dw`, `dd`, `dq` | Little endian data, low-bit truncation, quoted byte strings with `db` |
| `nop`, `nop count` | One byte or a hexadecimal repetition count |
| Modules and symbols | Quoted module names, module offsets, symbols, arithmetic and memory operands |
| Numeric forms | Hexadecimal default, `$`/`0x` hex, `#`/`(int)` decimal, `(float)`/`(double)` bit representations |
| Instructions | Intel x86/x64 integer arithmetic, stack operations, branches/calls, x87, SSE/SSE2 |
| `{$lua}`, `{$asm}` | Lua execution and returned assembly text through the Lua coordinator |
| `luacall(code)` | Single-line Lua statement, nested parentheses, escaped strings and Lua comments; ignores returns. All Lua blocks expand first, then inline calls run in source order, including during checks with `syntaxcheck` restored afterwards. |
| `loadbinary(address,path)` | Raw bytes at an explicit address without moving the assembly cursor; static dependencies captured before Lua, 16 MiB combined binary snapshot limit, unified patch conflicts/protection/restoration. Lua-generated binary dependencies are rejected. |
| `loadlibrary(path)` | Native x64 only. Runs before planning, including during checks; defaults to a cancellable 30-second wait. Reuses the same canonical loaded path; retains the DLL for the target lifetime and keeps interrupted operations queryable. |
| Module exports | Loaded DLL exports accept `module.dll.Export` and `"module.dll".Export`. Unique short names are accepted; ambiguous symbol references require qualification. Literal data, instruction mnemonics, prefixes, registers and operand-size keywords are not export references. Explicit local and user-registered symbols take precedence. |
| `createthreadandwait(address[,timeout])` | Native x64 only. Fixed whole-script layout and preflight, ordered write/flush/start/wait stages; decimal milliseconds, omitted/zero/negative means infinite. Timeout or cancellation retains recovery state and later stages remain uncommitted. Checks never start the thread. |
| `createthread(address)` | Native x64 only; null argument, asynchronous startup after patch writes, cache flushes and symbol publication. Checks validate the entry without starting a thread. Activation-owned execution records survive failures and interrupted cleanup. |

Branches use stable near forms unless explicitly short. No far-branch expansion
is allowed to enlarge an existing patch. `loop`/`jcxz` family retains its native
short-range restrictions. Instruction errors include the original script line;
generated assembly from a Lua return is attributed to the originating Lua block.

Scripts are bounded to 1 MiB; aggregate generated bytes and private allocations
per operation to 16 MiB, with a separate 16 MiB session global pool.
There is no implicit restoration of arbitrary Lua side effects. Cleanup is
conditional on the journal matching current target state. Check-mode temporary
allocations are also retained as recovery records if releasing them fails.

Unsupported controls fail explicitly, including C blocks, general preprocessor
conditionals and debugger operations. x86 injection hosts,
debugger/driver features and ABI V4 remain outside this increment.
MPX registers and HLE prefixes removed by the pinned AsmJit are rejected.
The build-directory compatibility adaptation leaves the vendored snapshots intact.

See [Phase 5 usage and recovery](phase5.md) for lifecycle and verification details.
See [Phase 7](phase7.md) for shared allocation lifetime, source tracking and
include snapshots. iced-x86 1.22.0 is statically linked with minimal features
for reassembly; ordinary text assembly retains the native backend.

## CE references and deliberate differences

The original four Phase 7 constructs were checked against CE official documentation and
`autoassembler.pas`, `Assemblerunit.pas`, and `symbolhandler.pas` at CE revision
[`ec45d5f47f92a239ba0bf51ec5d04a7509c3fd37`](https://github.com/cheat-engine/cheat-engine/tree/ec45d5f47f92a239ba0bf51ec5d04a7509c3fd37/Cheat%20Engine).

| Construct | Reference and project policy |
| --- | --- |
| globalalloc | [CE globalAlloc](https://wiki.cheatengine.org/index.php?title=Auto_Assembler:globalAlloc): cross-script reuse with exact size, near on first allocation. CER explicitly bounds the pool and binds it to session/process creation identity; target/CT replacement and explicit clear reclaim it after activation cleanup. |
| reassemble | [CE reassemble](https://wiki.cheatengine.org/index.php?title=Auto_Assembler:reassemble): preserve the original instruction's targets. CER uses [iced-x86 1.22.0](https://github.com/icedland/iced/blob/v1.22.0/src/rust/iced-x86/Cargo.toml), promotes jmp/jcc to near, never expands to far jumps/trampolines, and detects changed source bytes before writing. |
| align | [CE align](https://wiki.cheatengine.org/index.php?title=Auto_Assembler:align): modulo-based padding and default zero match the checked implementation; positive non-power-of-two boundaries are accepted. |
| include | [CE include](https://wiki.cheatengine.org/index.php?title=Auto_Assembler:include): CER uses only explicit file/CT/session origins, with no program-directory fallback search. Fragments cannot switch sections/languages, expansion precedes Lua, filenames do not expand defines, and disable uses saved content. |

CE semantics references: [number/allocation example](https://wiki.cheatengine.org/index.php?title=Tutorials:Auto_Assembler:Example_1),
[mixed Lua/ASM rules](https://wiki.cheatengine.org/index.php?title=Cheat_Engine:Auto_Assembler).

The 0.7.1 additions use the same pinned
[autoassembler.pas implementation](https://github.com/cheat-engine/cheat-engine/blob/ec45d5f47f92a239ba0bf51ec5d04a7509c3fd37/Cheat%20Engine/autoassembler.pas)
as their syntax and ordering reference. CER deliberately applies these bounds:

| Area | CER policy |
| --- | --- |
| Architecture and structures | Architecture blocks are paired, validated and nest at most 32 levels. Structures support the documented placeholder/reserve subset and reject ambiguous or conflicting names. |
| Binary dependencies | Both sections are snapshotted before Lua. Generated dependencies and implicit search directories are rejected; writes participate in conflict detection and conditional recovery. |
| Lua and library preprocessing | Lua blocks expand before inline calls and DLL loads. Checks run both with `syntaxcheck` restored, while planned writes and target worker starts remain suppressed. |
| Native execution | Only native x64 targets are supported. Loaded modules persist for the target lifetime; records and export caches are bound to PID plus creation identity, even with a shared executor. |
| Thread barriers and cleanup | Layout is fixed before execution. Wait interruption retains resources; DISABLE starts once, sends every activation its stop logic before collective waiting, and never forcibly terminates workers. Completed explicit stop writes persist; failed partial writes retain recovery bytes until threads have ended. |
