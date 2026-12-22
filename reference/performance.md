# Performance record

Measured numbers over time, with the conditions they were measured under.
Entries describe the commits they name and are not updated when the code
moves on. Add a new entry instead.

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
