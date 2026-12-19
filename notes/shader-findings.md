# Shader findings

- The core exports `ASSEMBLED_SIMPLE_SHADER_WGSL` as a one-file `concat!`
  of the same source as `SIMPLE_SHADER_WGSL`. The iced adapter re-exports
  the name, but its normal pipeline uses `SIMPLE_SHADER_WGSL` directly.
  The only in-tree comparison of the assembled source compares the same
  file with itself. Check downstream use of the alias before removing it
  and its equality test.
