# Shader findings

- The core embeds the dormant dilation shader `crates/sluggrs/src/shader.wgsl`
  through the private `_SHADER_WGSL` constant. No pipeline uses it, and its
  source has drifted from the active shader. Decide whether to retire it or
  bring it to parity with coverage tests. Update the shader descriptions in
  `docs/slug-glyph-design.md` and `docs/slug-glyph-investigation.md` accordingly.
