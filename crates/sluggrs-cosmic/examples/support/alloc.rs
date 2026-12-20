// Each allocation-profiled binary must register the allocator so hotpath
// receives allocation events during measured calls.
#[global_allocator]
static ALLOC: hotpath::CountingAllocator = hotpath::CountingAllocator::new();
