# Performance record

Measured numbers over time, with the conditions they were measured under.
Entries describe the commits they name and are not updated when the code
moves on. Add a new entry instead.

## Raster atlas pressure, 2026-12-22

`brokkr bench --rounds 6 --commit a316c27 --commit 4780eab raster-pressure`
ran on Linux with a Ryzen 9 5900X and RTX 3080. Each process recorded the
same 64 distinct 600x600 synthetic masks for 12 frames. Nine fit the
2048x2048 atlas. Each frame finished the atlas, submitted and waited for
the queue, without drawing. CPU times cover `record_with_depth` only.
The warm figure is the mean of the last 11 frames per process. The table
gives the median across six interleaved runs of each build.

| Metric | Baseline `a316c27` | Revised `4780eab` |
| --- | ---: | ---: |
| First record | 30.09 ms | 7.01 ms |
| Repeated record | 314.29 us | 6.84 us |
| First image requests | 64 | 64 |
| Image requests per repeated record | 55 | 0 |
| RSS increase before first submit | 19,812 KiB | 19,796 KiB |
| RSS increase after first drain | 19,812 KiB | 19,796 KiB |
| Increase in process high-water mark | 20,192 KiB | 19,802 KiB |

The host allocates and fills a fresh mask per request. Remembering omitted
image metrics saves that work on unchanged retries. Mask expansion now
looks up the 256 possible RGBA values. A saturated equal-weight grid also
skips the placement search. The comparison measures these changes together.

Memory deltas use each process's own post-setup baseline. Linux
`/proc/self/status` includes driver and allocator retention. Queue drain
did not materially reduce RSS. These readings cannot isolate VRAM or
attribute the peak to individual buffers. Separate `--alloc` profiles
reported about 266 MB and 35 MB allocated cumulatively in the 12 record
calls. Allocation volume fell much more than peak resident memory.

The timing runs are in invocation `16c3a39539c6459b8011fbea63b366e1`.
Use the per-run `record.kv` values for CPU time and memory. The invocation
wall also includes device setup. The allocation runs are `c4040b2f` and
`21041e01`.

## Bitmap glyph shader, 2026-12-22

What correct edges at fractional scroll cost the raster fallback shader.

**Workload:** `brokkr bench bitmap`. Eight layers of 64x64 translucent
color bitmaps cover a 1920x1080 `Bgra8UnormSrgb` target, about 16.6 million
blended bitmap pixels per frame. Whole-pixel and fractional frames
alternate. The fractional offset is 0.25 px on both axes. Times are GPU
timestamps around the render pass, which includes the clear.

**Machine:** RTX 3080, Linux, single-sampled target.

| Shader | Commit | Whole-pixel | Fractional |
|---|---|---:|---:|
| One hardware-filtered sample, wrong edges | `a3a63da` | 223 us | 223 us |
| Four texel loads, filtered in the shader | `0f05325` | 266 us (+19%) | 296 us (+33%) |
| One load when both weights are zero | `ecf1f81` | 250 us (+12%) | 280 us (+26%) |

Each figure is the typical median of 300 frames over 16 process runs. The
second and third shaders ran in two groups of eight, one on each side of the
first. The groups agreed within about 1%.

Reading the numbers:

- One full-screen layer of bitmaps costs about 3 us more than with the
  hardware filter at whole-pixel positions, and about 7 us more at
  fractional ones.
- At a fractional position each quad covers 65x65 pixels instead of 64x64,
  about 3% more. The first shader did not draw that extra pixel, so part of
  its fractional advantage is work it skipped.
- Four loads did not cost four times as much. The hardware filter also
  reads four texels.
- The single load recovers about a third of the whole-pixel cost. What the
  rest is spent on has not been measured. The shader also interpolates more
  values, computes the sample position and checks bounds.

Not covered: integrated and mobile GPUs, where the balance between texture
reads and arithmetic can differ, and MSAA targets.

The bench was added in `ecf1f81`. The two older shaders were measured by
restoring `src/renderer/raster_text.rs` and `src/renderer/raster_text.wgsl`
from their commits under that bench, so `brokkr bench --commit` cannot
reproduce them directly.
