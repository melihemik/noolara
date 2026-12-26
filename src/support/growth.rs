//! For tests: what strangers send may be long, but must not keep the server busy for long.

use std::time::Instant;

const FEW: usize = 50;
const MANY: usize = 1_000 * FEW;
/// Right between those who take 1,000 times as long for 1,000 times as much, and those who compare
/// each piece with all others, and so take 1,000,000 times as long.
const LIMIT: u32 = 30_000;

/// Do some work on a few pieces and on many, and fail if it takes much longer for each of the many.
/// Unlike a limit in seconds, this hardly depends on how fast the computer is, and what else it does.
pub(crate) fn assert_steady(name: &str, work: impl Fn(usize)) {
    let time = |pieces| {
        let started = Instant::now();
        work(pieces);
        started.elapsed()
    };
    let few = (0..5).map(|_| time(FEW)).min().unwrap_or_default();
    let many = time(MANY);
    assert!(many < few * LIMIT, "{name}: {few:?} for {FEW} pieces, but {many:?} for {MANY}");
}

#[test]
fn steady_work() {
    let count = |pieces: usize| (0..pieces).for_each(|piece| drop(std::hint::black_box(vec![piece])));
    assert_steady("one after the other", count);
    let result = std::panic::catch_unwind(|| assert_steady("each with some others", |pieces| (0..pieces).for_each(|_| count(pieces / 50))));
    assert!(result.is_err());
}
