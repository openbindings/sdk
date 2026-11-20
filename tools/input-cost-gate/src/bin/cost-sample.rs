use openbindings_input_cost_gate::{catalog, meter::CountingAllocator, sample};

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

fn main() {
    let standard_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let phase = if openbindings_input_cost_gate::meter::in_call() {
            "measured call"
        } else {
            "fixture or observation"
        };
        eprintln!("sampling phase = {phase}");
        standard_hook(info);
    }));
    let mut args = std::env::args().skip(1);
    let id = args.next().expect("expected family from families.tsv");
    let n = args
        .next()
        .and_then(|s| s.parse::<usize>().ok())
        .expect("expected grid size");
    assert!(args.next().is_none());
    let family = catalog().find(|f| f.id == id).expect("unknown family");
    assert!(family.sizes.contains(&n), "size outside fixed grid");
    // Initialize the clocks and family-specific process caches on the same
    // small input in every child. Each observation rebuilds its input owners.
    drop(sample(&family, family.sizes[0]));
    for _ in 0..3 {
        println!("{}", sample(&family, n));
    }
}
