# sluggrs

GPU-based vector text rendering using the Slug algorithm. Drop-in
replacement for cryoglyph in iced's wgpu text rendering pipeline. Evaluates
quadratic bezier curves per-pixel in fragment shaders -
resolution-independent, no texture atlas needed.

## Project structure

### iced adapter (`src/`, root package `sluggrs-iced`)
- `lib.rs` - Public API, core and cosmic_text re-exports, adapter shader sources
- `glyph_cache.rs` - GlyphKey, GlyphEntry, GlyphMap for resolution-independent caching
- `gpu_cache.rs` - Shared GPU state (shader, bind group layouts, pipeline cache)
- `text_atlas.rs` - Curve + band texture management, glyph upload, texture growth
- `text_renderer.rs` - prepare() + render() pipeline matching cryoglyph's interface
- `raster_text.rs` + `raster_text.wgsl` - Raster fallback for non-vector
  glyphs (absorbed from iced)
- `viewport.rs` - Screen resolution uniform buffer
- `types.rs` - Resolution, TextBounds, TextArea, ColorMode, error types
### Core (`crates/sluggrs/src/`, package `sluggrs`)

- `lib.rs` - GlyphInstance and vector shader sources
- `outline.rs` - Glyph extraction via skrifa, cubic-to-quadratic conversion, COLR
- `prepare.rs` - Line segment perturbation and synthetic italic shear
- `prep.rs` - Mono glyph preparation, paired with the adapter's commit_mono
- `band.rs` - Spatial index for shader curve lookup
- `simple_shader.wgsl` - Vector fill shader with half-pixel quad padding

### Other
- `examples/demo.rs` - Standalone wgpu/winit demo
- `examples/demo2.rs` - Demo with viewport scroll + MSAA
- `examples/hotpath.rs` - Profiling binary for brokkr
- `examples/email_bench.rs`, `email2_bench.rs`, `gpu_bench.rs` - Benchmark
  targets (email-client scale, mixed-locale, GPU timing)
- `tests/` - Spike tests and unit tests (GPU-only tests are ignored by default)
- `reference/` - `core-api.md` (the core contract and GPU ABI) and
  `iced-adapter.md` (how the adapter maps onto iced)
- `docs/public/` - the README screenshot
- `research/` (gitignored) - reference checkouts and docs: Slug reference
  shaders, fontations, cosmic-text, cryoglyph, glyphon, vello, mesa,
  wgpu-naga, gpuweb spec, Vulkan spec, NVIDIA shader guides, JCGT paper, and
  other Slug implementations. Two of them are the consumers:
  - `research/iced` - read-only inspection copy of the iced fork
    (`folknor/iced`, branch `sluggrs`): see `wgpu/src/text.rs` for how iced
    drives sluggrs. The fork is developed elsewhere; never edit or build it
    here. Its `origin` is upstream squidowl; update it with
    `git fetch fork` and a reset to `fork/sluggrs`, never `git pull`.
  - `research/gpui` - GPUI (`zed-industries/gpui`) pinned at tag `v0.3.0`.
    Its wgpu renderer is `crates/gpui_renderer_wgpu`; glyphs are painted
    through `Window::paint_glyph` in `crates/gpui/src/window.rs` and drawn
    from the closed `Primitive` enum in `crates/gpui/src/scene.rs`.

## brokkr

All builds, tests, and profiling go through `brokkr`, the shared dev tool.
Never raw `cargo` - no exceptions, including for quick iteration while
implementing. `brokkr check` is the
default: it covers clippy and the test suite in one command. Whether a
given session may run brokkr at all is stated per session; when in doubt,
don't - the orchestrator runs the checks.

If brokkr reports a lock (`already locked by PID`), another project is using it.
Wait and retry - the lock exists to prevent concurrent benchmark interference.

### Available in sluggrs
```sh
brokkr check                                  # clippy, rustdoc, tests, member check
brokkr check -- --test glyph_pipeline_test    # run one test file
brokkr check --profile gpu                    # adapter tests including the GPU-gated ones
brokkr bench                                  # list the declared benches
brokkr bench render                           # uninstrumented timing, 3 iterations
brokkr bench --hotpath render                 # per-function timing profile
brokkr bench --alloc render                   # allocation profile
brokkr bench --iterations 10 email            # more iterations
brokkr bench --commit 736e18c render          # build + bench an old commit (brokkr-managed worktree)
brokkr bench --rounds 6 --commit main~1 --commit main render   # interleaved A/B of two builds
brokkr bench --dry-run render                 # check the invocation, build nothing
brokkr visual [snapshot] [--all]              # run visual snapshot tests
brokkr fmt                                    # cargo fmt (args forwarded raw)
brokkr list                                   # list snapshots and approval state
brokkr approve <snapshot>                     # record current output as accepted baseline
brokkr report <run_id>                        # show detailed results for a past run
brokkr visual-status                          # dashboard: all snapshots vs approved baselines
brokkr results                                # last 20 results
brokkr results <uuid>                         # look up by UUID prefix
brokkr results --invocation ID                # summarize a --rounds A/B
brokkr results --commit abc1                  # filter by commit prefix
brokkr env                                    # show environment info
brokkr clean                                  # clean build artifacts and scratch data
brokkr history                                # browse command history
```

Benches are Lua script benches (`brokkr man bench`, `brokkr man bench-config`),
declared as `[bench.NAME]` tables in `brokkr.toml`: `render` (examples/hotpath.rs),
`email`, `email2`, `shared-buffer`, `atlas-repopulate` and `gpu` (example target `gpu_bench`). They all
share `bench/example.lua`: it runs the example once as the measured call,
marked for hotpath capture, and parses its `key=value` stderr lines (via
`bench/lib/kv.lua`) into `record.kv`. Every example must print `elapsed_ms`,
and the script fails the run without it. To add a bench, write the example,
give it an `[[example]]` entry in `Cargo.toml`, and add a `[bench.NAME]` table
with `script_file = "bench/example.lua"` and `target` naming the example
(plus `hotpath_features`/`alloc_features` if it holds a hotpath guard).
Examples that set `alloc_features` include the feature-gated allocator in
`examples/support/alloc.rs`.

### Verifying changes that can alter rendered output

A plain `brokkr check` is not enough. Also run `brokkr visual --all` against the
approved baselines, and the GPU-gated test suite (`brokkr check --profile gpu`).
The GPU-gated tests are `#[ignore]`d, so a plain `brokkr check` skips them,
and they hold tests a snapshot cannot catch - e.g.
`tests/solver_regression_test.rs`, which pins the
solver cancellation fix at an exact subpixel witness no snapshot scene hits.
For performance work, profile with `brokkr bench --hotpath render` (or the
relevant bench) and A/B with `brokkr bench --rounds`.

## Profiling

The hot functions carry `#[hotpath::measure]`: outline extraction, band
building, the core's mono glyph commit and the adapter's record pass.
Search for the attribute for the current set.

Runs go to the per-user bench store / results server, not to git.
`.brokkr/results.db` holds the history from the retired `brokkr hotpath`
command; it stays committed but new runs no longer land in it. A run on a
dirty tree is stored but marked dirty and never compared, so commit before
benchmarking anything you want to compare.

Each example's `key=value` stderr lines land in the run's `record.kv`
(the render bench: `distinct_glyphs`, `cold_prepare_us`,
`warm_prepare_avg_us`, `mixed_prepare_avg_us`, `buffer_bytes`,
`gpu_text_render_us` and more). `brokkr results UUID` shows them.

### Cross-commit A/B

- `brokkr bench render` builds the example bare (no hotpath
  instrumentation) and runs it 3 times - these uninstrumented walls are
  the numbers to compare across commits. `--hotpath` and `--alloc` runs
  pair only with their own kind.
- `--commit <sha>` builds and benchmarks an old commit in a brokkr-managed
  worktree, leaving the working tree alone. Worktrees are persistent (with
  their own target dir, deliberately not the shared one); remove them with
  `brokkr clean --worktrees` when done.
- `brokkr bench --rounds 6 --commit A --commit B render` runs an
  interleaved A/B (ABBA order); `brokkr results --invocation ID`
  summarizes it.

### GPU profiling

Both CPU and GPU profiling run headless - no user interaction needed.

- `brokkr bench render` measures CPU-side prepare AND GPU fragment shader
  time via wgpu-profiler timestamp queries. Renders to an offscreen 1920x1080
  texture. The `gpu_text_render_us` KV is stored in the run's record.
  `brokkr bench gpu` is the dedicated fragment-shader timing bench.
- `brokkr run demo` also emits `gpu_text_render_ms` to stderr on each
  redraw (5 warmup frames at startup flush the profiler pipeline). A
  window opens but GPU timing is captured automatically.
- Requires TIMESTAMP_QUERY + TIMESTAMP_QUERY_INSIDE_PASSES wgpu features
  (NVIDIA, AMD, Intel desktop all support these). Gracefully disabled if
  unavailable.

An early baseline, measured before the core/adapter split (RTX 3080, 92
glyphs): CPU prepare 753us, GPU render 11us (headless offscreen) / 71us
(windowed with compositor).

## Lints

Cargo.toml has 27 clippy deny-level rules covering style, error handling,
async safety, and no-debug-code. Performance-constraining lints (`cast_*`,
`float_cmp`, `indexing_slicing`) are intentionally excluded - speed at all
costs.

## Tech stack

- Rust (edition 2024, MSRV per `rust-version` in `Cargo.toml`)
- cosmic-text (shaping, layout, font system) - the same git rev as iced, see below
- skrifa (glyph outline extraction) - the version cosmic-text uses, see below
- wgpu (GPU textures, render pipeline) - the major iced uses, see below
- hotpath (function-level profiling, brokkr integration)
- WGSL shaders (translated from Slug HLSL reference, MIT licensed)

### Deliberate version pins

`ccu` will report skrifa and wgpu as outdated. Both are pinned on purpose,
and cosmic-text is a git dependency on purpose:

- **cosmic-text must be the exact crate iced uses.** cosmic-text types
  (`Buffer`, `FontSystem`) cross the sluggrs/iced API boundary, so both must
  resolve to one crate. Upstream iced depends on an experimental fork
  (`hecrj/cosmic-text`, pinned by git rev) whose APIs iced's own code uses,
  so sluggrs pins the same rev - cryoglyph does the same. A
  `[patch.crates-io]` in iced would not work: patches only apply in the root
  workspace, so downstream apps would still get two cosmic-texts. Whenever
  an iced catch-up bumps the rev, bump it here too.
- **skrifa tracks cosmic-text, not latest.** Our skrifa pin matches the
  version cosmic-text depends on directly, so the two dedup; swash pulls in
  a newer skrifa of its own. Bumping ours to latest would put yet another
  skrifa in every downstream build for no gain, since skrifa is internal to
  sluggrs (not re-exported, no types cross the iced boundary). Bump only
  when cosmic-text does.
- **wgpu must match iced.** wgpu types (`Device`, `RenderPass`,
  `TextureFormat`) cross the sluggrs/iced API boundary, so a new wgpu major
  has to wait for upstream iced. `wgpu-profiler` (dev-only) must be a
  release built for the same wgpu major.

hotpath has no downstream coupling and can be bumped freely.

## Rules

### General rules

- Don't use gremlins! Em-dash, en-dash, strange quotes, whatever - they're all verboten.
- Don't remind the user of the rules. They wrote them, so they know them.
- The user can exempt you from any rule at any time.

### Bash rules

- Never read or write from `/tmp`. All data lives in the project.
- Never run raw `cargo`, `curl`, `pkill`. Use `brokkr`.

## Document folders

The standing layout, across every project. Three live folders plus one retired,
split by durability first, subject second.

| Folder | Contents | Rule |
|---|---|---|
| `reference/` | Durable in-repo reference for anyone working on or with the code - how the thing is built and why: `architecture.md`, `technical-implementation-spec.md`, `performance.md` (the durable record of measured numbers over time), invariants, protocol contracts | Citable from source as a source of truth. What it says must be true. |
| `docs/` | Durable in-repo documentation of how the thing is used - guides, CLI reference, the consumer-facing API surface. Sometimes exposed as a hand-edited VitePress gh-pages site | Same must-be-true rule. |
| `notes/` | Transient - work items (`todo.md`), future plans, hypotheticals, bug reports, research, analysis. Things that will die | No truth guarantee. Nothing durable cites it. |
| `plans/` | Retired | Plan documents are transient: they go in `notes/`. |

`reference/` and `docs/` are both durable and both binding. The difference is
subject, not audience: `reference/` covers how the thing is built and why - what
you need in order to change it safely - while `docs/` covers how it is used. A
developer or library consumer reads both. Where a project publishes a site,
`docs/` is what gets published; the folder means the same thing either way.
`notes/` is neither durable nor binding, which is the whole point of keeping it
separate: a document that may be wrong must not sit where a document that must
be right is expected.

The dependency direction is therefore one-way. `notes/` may cite `docs/` and
`reference/`; nothing durable may cite `notes/` - not a code comment, not
`docs/`, not `reference/`. A code comment must carry its full context, because
it outlives the note.

**Root-level convention files are exempt.** `AGENTS.md`, `CLAUDE.md`,
`README.md`, `LICENSE`, `CHANGELOG.md` and their kin are found by tooling and by
convention at the repository root, and stay there. These folders govern
documents we chose where to put, not files whose location is dictated.

In `notes/`, `docs/` and `reference/` alike, avoid citing source line numbers -
they drift fast.
