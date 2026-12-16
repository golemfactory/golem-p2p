//! The counts against allocations of known size, with the allocator
//! installed in this test binary.

#[global_allocator]
static ALLOC: alloc_count::Counting = alloc_count::Counting;

#[test]
fn counts_known_allocations() {
    assert!(alloc_count::installed());
    let check = alloc_count::check().unwrap();
    assert!(check.ok(), "{check:?}");
    assert_eq!(check.cases.len(), 5);

    // The live total and the peak see a large buffer (other threads of the
    // test harness may allocate meanwhile, but not 64 MiB).
    let before = alloc_count::live();
    alloc_count::reset_peak();
    let big = std::hint::black_box(vec![0u8; 64 << 20]);
    let during = alloc_count::live();
    assert!(
        during >= before + (64 << 20) - (1 << 20),
        "{before} {during}"
    );
    drop(big);
    assert!(alloc_count::peak() >= before + (64 << 20) - (1 << 20));
    assert!(alloc_count::live() < before + (1 << 20));
    let n = alloc_count::allocations();
    let b = std::hint::black_box(Box::new(1u32));
    assert!(alloc_count::allocations() > n);
    drop(b);
}
