# Benchmark findings

- `brokkr bench --alloc atlas-repopulate` enables `hotpath-alloc` in
  `brokkr.toml`, but `examples/atlas_repopulate_bench.rs` installs no
  `hotpath::CountingAllocator`. The guard alone cannot count allocations.
  Install the feature-gated global allocator used by the other profiling
  examples and verify the allocation report for this benchmark.
