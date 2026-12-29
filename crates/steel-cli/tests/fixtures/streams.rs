use std::num::Wrapping as W;

#[repr(C)]
struct View(*const i32, usize);

impl From<&[i32]> for View {
    fn from(a: &[i32]) -> Self {
        Self(a.as_ptr(), a.len())
    }
}

unsafe extern "C" {
    fn reused(a: &View, b: &View) -> i32;
    fn contrast(a: &View, b: &View) -> i32;
    fn biased(a: &View, b: &View, k: i32) -> i32;
    fn pipeline(a: &View, b: &View) -> i32;
    fn features(a: &View, b: &View) -> i32;
    fn minimum(a: &View, b: &View) -> i32;
    fn maximum(a: &View, b: &View) -> i32;
    fn envelope(a: &View, b: &View) -> i32;
    fn weighted(a: &View, b: &View) -> i32;
    fn cancelled(a: &View, b: &View) -> i32;
    fn stages(a: &View, b: &View) -> i32;
    fn trimmed(a: &View, b: &View) -> i32;
    fn exact(a: &View, b: &View) -> i32;
    fn reverse(a: &View, b: &View) -> i32;
    fn band(a: &View, b: &View) -> i32;
    fn opposite(a: &View, b: &View) -> i32;
    fn strength(a: &View, b: &View) -> i32;
    fn drop_second(a: &View, b: &View) -> i32;
    fn erased(a: &View, b: &View, n: usize) -> i32;
    fn squared(a: &View) -> i32;
    fn across(a: &View, b: &View, c: &View) -> i32;
}

fn check(xs: &[i32], ys: &[i32]) {
    let (a, b) = (View::from(xs), View::from(ys));
    let (mut energy, mut dot, mut lo, mut hi) = (W(3), W(5), W(0), W(0));
    let mut reused_sum = W(0);
    let mut delta = W(9);
    for (&x, &y) in xs.iter().zip(ys) {
        reused_sum += (W(x) - W(y)) * W(y);
        delta += W(x) - W(y);
        energy += W(x) * W(x);
        dot += W(x) * W(y);
        lo += W(x.min(y));
        hi += W(x.max(y));
    }
    // Use the source computation for the reference, including initial values.
    let prefix = ys.iter().zip(xs).fold(W(7), |s, (&x, &y)| s - W(x) * W(y));
    let features_ref = energy + dot;
    let weighted_ref = W(3) * dot - W(2) * prefix;
    // The backing slices are live and immutable throughout these calls.
    unsafe {
        assert_eq!(W(reused(&a, &b)), reused_sum);
        assert_eq!(W(contrast(&a, &b)), delta);
        for k in [7, i32::MAX] {
            assert_eq!(
                W(biased(&a, &b, k)),
                dot - W(5) + W(k) * W(xs.len() as i32 + 1)
            );
        }
        assert_eq!(W(pipeline(&a, &b)), features_ref + features_ref - energy);
        assert_eq!(W(stages(&a, &b)), energy + dot + dot);
        assert_eq!(W(features(&a, &b)), features_ref);
        assert_eq!(W(minimum(&a, &b)), lo);
        assert_eq!(W(maximum(&a, &b)), hi);
        assert_eq!(W(envelope(&a, &b)), lo + hi);
        assert_eq!(W(band(&a, &b)), lo - hi);
        assert_eq!(W(weighted(&a, &b)), weighted_ref);
        assert_eq!(W(strength(&a, &b)), weighted_ref * W(i32::MAX));
        assert_eq!(W(cancelled(&a, &b)), weighted_ref - dot * W(5));
        assert_eq!(W(trimmed(&a, &b)), energy);
        assert_eq!(W(drop_second(&a, &b)), energy);
        assert_eq!(W(opposite(&a, &b)), energy - dot);
        assert_eq!(W(reverse(&b, &a)), features_ref);
        assert_eq!(W(squared(&a)), energy + W(2));
        assert_eq!(erased(&a, &b, xs.len()), 0);
        assert_eq!(W(across(&a, &b, &a)), dot + energy + W(2));
        if xs.len() >= 17 {
            let p = xs
                .iter()
                .zip(ys)
                .take(17)
                .fold(W(7), |s, (&x, &y)| s - W(x) * W(y));
            assert_eq!(W(exact(&a, &b)), p + p);
        }
    }
}

fn main() {
    let data: Vec<_> = (0..16512i32)
        .map(|i| match i {
            0 => i32::MIN,
            1 => i32::MAX,
            2 => 0,
            3 => -1,
            _ => i.wrapping_mul(1640531513),
        })
        .collect();
    if let Some(case) = std::env::args().nth(1) {
        let a = View::from(&data[..32]);
        let short = View::from(&data[..31]);
        // Every descriptor is valid. The source requires more elements
        // than one of them provides, including when the result cancels.
        std::hint::black_box(unsafe {
            match case.as_str() {
                "cancelled" => cancelled(&a, &short),
                "trimmed" => trimmed(&a, &short),
                "reused" => reused(&a, &short),
                "contrast" => contrast(&a, &short),
                "biased" => biased(&a, &short, 7),
                "unused" => drop_second(&a, &short),
                "stages" => stages(&a, &short),
                "reverse" => reverse(&short, &a),
                "count" => erased(&short, &a, 32),
                "wide" => erased(&a, &a, 1usize << 32),
                "third" => across(&a, &a, &short),
                _ => unreachable!(),
            }
        });
        return;
    }
    let independent: Vec<_> = data.iter().copied().rev().collect();
    for n in (0..=131).chain([
        255, 256, 257, 511, 1023, 4096, 8191, 8192, 8200, 8255, 16385,
    ]) {
        for off in 0..8 {
            let a = &data[off..][..n];
            check(a, &independent[7 - off..][..n + 1]);
            check(a, &data[off + 8..][..n]);
            check(&data[off + 16..][..n], a);
            check(a, a);
        }
    }
}
