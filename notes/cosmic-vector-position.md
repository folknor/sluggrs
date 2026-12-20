# Cosmic vector positioning with shaping offsets

The cosmic facade in `crates/sluggrs-cosmic/src/lib.rs` preserves the old
vector placement. It adds the x shaping offset directly to layout pixels
and supplies the y shaping offset alone. At the pinned cosmic-text revision
`6adc236`, the offsets are expressed in em. `LayoutGlyph::physical` uses
`x + font_size * x_offset` and `y - font_size * y_offset` before placement and
quantization. Raster fallback follows that method and includes the rounded
run baseline.

A glyph with an Advanced shaping offset, such as a positioned combining
mark, can land in the wrong place on the vector path and jump when vector
overflow routes it to raster. Fix the facade to supply layout-pixel
coordinates using cosmic's unquantized positioning. Add a real shaping
fixture with a nonzero offset and check vector/raster positions within the
raster quantization allowance.
