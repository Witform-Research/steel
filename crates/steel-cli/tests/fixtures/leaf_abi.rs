use std::num::Wrapping as W;

#[repr(C)]
struct View(*const i32, usize);

unsafe extern "C" {
    fn stride(x: i32, y: i32) -> i32;
    fn shared(x: i32, y: i32) -> i32;
    fn rank(x: i32, y: i32) -> i32;
    fn wrap_scale(x: i32, y: i32) -> i32;
    fn live_arm(x: i32, y: i32, z: i32) -> i32;
    fn pitch(x: i32) -> i32;
    fn flip(x: i32) -> i32;
    fn feedback(seed: i32, n: usize) -> i32;
    fn offset_feedback(n: usize, seed: i32) -> i32;
    fn swing(seed: i32, n: usize) -> i32;
    fn swapped(n: usize, seed: i32) -> i32;
    fn reverse_cap(x: i32, y: i32, z: i32) -> i32;
    fn reverse_add(x: i32, y: i32, z: i32) -> i32;
    fn live_add(x: i32, y: i32) -> i32;
    fn double_score(x: i32, y: i32) -> i32;
    fn square_score(x: i32, y: i32) -> i32;
    fn credit(x: i32, y: i32) -> i32;
    fn reverse_credit(x: i32, y: i32) -> i32;
    fn recover(x: i32, y: i32) -> i32;
    fn low_twice(x: i32, y: i32) -> i32;
    fn product_pair(x: i32, y: i32) -> i32;
    fn other_order(x: i32, y: i32) -> i32;
    fn other_arg(x: i32, y: i32, z: i32) -> i32;
    fn mixed15(seed: i32, n: usize) -> i32;
    fn wide3(n: usize, x: i32) -> i32;
    fn score(x: i32, y: i32) -> i32;
    fn capped(x: i32, y: i32, t: i32) -> i32;
    fn low_two(x: i32, y: i32, u: i32, v: i32) -> i32;
    fn score_cap(x: i32, y: i32, t: i32) -> i32;
    fn score_offset(x: i32, y: i32, t: i32) -> i32;
    fn add_min(x: i32, y: i32, t: i32) -> i32;
    fn sorted_sum(x: i32, y: i32) -> i32;
    fn sum3(x: i32, y: i32, t: i32) -> i32;
    fn cap_const(x: i32, y: i32) -> i32;
    fn keep_x(x: i32, y: i32) -> i32;
    fn keep_cmp(x: i32, y: i32) -> i32;
    fn keep_expr(x: i32, y: i32) -> i32;
    fn twice_min(x: i32, y: i32) -> i32;
    fn low_high(x: i32, y: i32, z: i32) -> i32;
    fn high(x: i32, y: i32, u: i32, v: i32) -> i32;
    fn high_rev(x: i32, y: i32, u: i32, v: i32) -> i32;
    fn low_rev(x: i32, y: i32, u: i32, v: i32) -> i32;
    fn same_term(x: i32, y: i32, z: i32) -> i32;
    fn diff(x: i32, y: i32, z: i32) -> i32;
    fn flipped(x: i32, y: i32, z: i32) -> i32;
    fn weighted(x: i32, y: i32, z: i32) -> i32;
    fn wide_scale(x: i32, y: i32) -> i32;
    fn factored(x: i32, y: i32) -> i32;
    fn alt_scale(x: i32, y: i32) -> i32;
    fn reverse(x: i32, y: i32) -> i32;
    fn equal(x: i32, y: i32) -> i32;
    fn unequal(x: i32, y: i32) -> i32;
    fn same(x: i32) -> i32;
    fn poly1(n: usize, x: i32) -> i32;
    fn poly2(n: usize, x: i32) -> i32;
    fn poly4(n: usize, x: i32) -> i32;
    fn poly8(n: usize, x: i32) -> i32;
    fn plain(seed: i32, n: usize) -> i32;
    fn offset(seed: i32, n: usize) -> i32;
    fn large(seed: i32, n: usize) -> i32;
    fn sum(a: &View) -> i32;
    fn dot(a: &View, b: &View) -> i32;
    fn difference(a: &View) -> i32;
}

fn check(x: i32, y: i32, n: usize) {
    let (a, b) = (W(x), W(y));
    let cycle = a * W(n as i32) + W(2) * W((n / 4) as i32) + W(i32::from(n % 4 == 2));
    // All scalar inputs, including the extrema, are legal at this ABI.
    unsafe {
        let expected = if x < y { a * W(3) + b } else { a - b * W(2) };
        assert_eq!(W(score(x, y)), expected);
        let (u, v) = (n as i32, (n >> 32) as i32);
        let other = W(u) + W(v);
        assert_eq!(W(reverse_cap(x, y, u)), expected.min(W(u)));
        assert_eq!(W(reverse_add(x, y, u)), expected + W(u));
        assert_eq!(W(live_add(x, y)), expected + a);
        assert_eq!(W(double_score(x, y)), expected + expected);
        assert_eq!(W(square_score(x, y)), expected * expected);
        assert_eq!(W(credit(x, y)), expected + a.min(b));
        assert_eq!(W(reverse_credit(x, y)), expected + a.min(b));
        assert_eq!(W(recover(x, y)), expected + b);
        assert_eq!(W(low_twice(x, y)), W(2) * a.min(b));
        assert_eq!(W(product_pair(x, y)), a * b);
        let eq = if x == y { a * W(3) + b } else { a - b * W(2) };
        assert_eq!(W(other_order(x, y)), eq + a.min(b));
        assert_eq!(W(other_arg(x, y, u)), expected + a.min(W(u)));
        // Count visits per residue, independently of prefix tables.
        let visits =
            |i: usize, period: usize| W((n / period) as i32) + W(i32::from(i < n % period));
        let mut total = W(13);
        for i in 0..15 {
            total -=
                [W(3), a, W(12)][i % 3] * [a, W(4), W(11), a - W(1), W(2)][i % 5] * visits(i, 15);
        }
        assert_eq!(W(mixed15(x, n)), total);
        let wide = W(17) + a * (a * visits(0, 3) + W(100000) * visits(1, 3) + W(3) * visits(2, 3));
        assert_eq!(W(wide3(n, x)), wide);
        assert_eq!(W(stride(x, y)), a + W(8) * b + W(17));
        assert_eq!(W(shared(x, y)), a + W(4) * b - W(19));
        assert_eq!(
            W(rank(x, y)),
            if x < y { expected + W(17) } else { expected }
        );
        assert_eq!(wrap_scale(x, y), y);
        assert_eq!(
            W(live_arm(x, y, u)),
            if x < y { expected + W(u) } else { expected }
        );
        assert_eq!(W(pitch(x)), a * W(8) - W(37));
        assert_eq!(W(flip(x)), W(37) - a);
        assert_eq!(W(capped(x, y, u)), (a + b).min(W(u)));
        assert_eq!(W(low_two(x, y, u, v)), (a + b).min(other));
        assert_eq!(W(score_cap(x, y, u)), expected.min(W(u)));
        assert_eq!(W(score_offset(x, y, u)), expected + W(u));
        assert_eq!(W(add_min(x, y, u)), a.min(b) + W(u));
        assert_eq!(W(sorted_sum(x, y)), a + b);
        assert_eq!(W(sum3(x, y, u)), a + b + W(u));
        assert_eq!(W(cap_const(x, y)), (a + b).min(W(180)));
        assert_eq!(W(keep_x(x, y)), expected + a);
        assert_eq!(W(keep_cmp(x, y)), expected.min(a));
        assert_eq!(W(keep_expr(x, y)), expected.min(a + b));
        assert_eq!(W(twice_min(x, y)), a.min(b) * W(2));
        assert_eq!(W(low_high(x, y, u)), a.min(b) + a.max(W(u)));
        assert_eq!(W(high(x, y, u, v)), (a - b).max(other));
        assert_eq!(W(high_rev(x, y, u, v)), (a - b).max(other));
        assert_eq!(W(low_rev(x, y, u, v)), (a - b).min(other));
        assert_eq!(W(same_term(x, y, u)), (a + W(u)).min(b + W(u)));
        assert_eq!(W(diff(x, y, u)), a.min(b) - W(u));
        assert_eq!(W(flipped(x, y, u)), if x < y { a - W(u) } else { W(u) - b });
        assert_eq!(W(weighted(x, y, u)), a.min(b) * W(u));
        assert_eq!(
            W(reverse(x, y)),
            if y <= x { b - a * W(2) } else { a + b * W(5) }
        );
        assert_eq!(W(equal(x, y)), if x == y { a - b } else { a + b * W(4) });
        assert_eq!(
            W(unequal(x, y)),
            if x != y { a * W(2) + b } else { a - b * W(2) }
        );
        assert_eq!(W(same(x)), -a);
        assert_eq!(
            W(factored(x, y)),
            if x < y {
                a * W(9) + b * W(63)
            } else {
                a - b * W(2)
            }
        );
        assert_eq!(
            W(wide_scale(x, y)),
            if x > y {
                a - b * W(8)
            } else {
                a * W(9) + b * W(4)
            }
        );
        assert_eq!(
            W(alt_scale(x, y)),
            if y >= x {
                a * W(2) + b * W(3)
            } else {
                b - a * W(4)
            }
        );
        for (scale, actual) in [
            (1, poly1(n, x)),
            (-2, poly2(n, x)),
            (4, poly4(n, x)),
            (-8, poly8(n, x)),
        ] {
            let q = W((n / 2) as i32);
            let odd = W((n % 2) as i32);
            let bias = W(if scale < 0 { -7 } else { 7 });
            let expected =
                W(11) + (q + odd) * (a * a * W(scale) + bias) + q * (W(3) * a * W(scale) + bias);
            assert_eq!(W(actual), expected, "scale={scale}, x={x}, n={n}");
        }
        assert_eq!(W(plain(x, n)), cycle);
        assert_eq!(W(offset(x, n)), cycle + W(37));
        assert_eq!(W(large(x, n)), cycle + W(i32::MAX));
    }
}

// Independent binary composition of the original state update. This also
// covers counts too large to test by stepping through the source loop.
fn affine(mut x: W<i32>, m: W<i32>, steps: &[W<i32>], n: usize) -> W<i32> {
    let mut q = n / steps.len();
    let mut scale = W(1);
    let mut delta = W(0);
    for &v in steps {
        scale *= m;
        delta = delta * m + v;
    }
    while q != 0 {
        if q & 1 != 0 {
            x = x * scale + delta;
        }
        delta = delta * scale + delta;
        scale *= scale;
        q >>= 1;
    }
    for &v in &steps[..n % steps.len()] {
        x = x * m + v;
    }
    x
}

fn recurrences() {
    for seed in [
        i32::MIN,
        i32::MAX,
        -1431655765,
        -12345,
        -15,
        -1,
        0,
        1,
        7,
        121,
        567890,
    ] {
        let s = W(seed);
        let mut a = W(0);
        let mut b = W(17);
        for n in 0..=1024 {
            unsafe {
                assert_eq!(W(swing(seed, n)), a, "seed={seed}, n={n}");
                assert_eq!(W(swapped(n, seed)), b, "seed={seed}, n={n}");
            }
            let d = [W(5), s, W(11)][n % 3];
            a = if a < s { a + d } else { a - d };
            let e = [s, W(7), W(3), W(2)][n % 4];
            b = if b >= s { b + e } else { b - e };
        }
        let edges = (1..64).flat_map(|bit| {
            let n = 1usize << bit;
            [n - 1, n, n + 1]
        });
        for n in (0..512)
            .chain(edges)
            .chain([0x12345678_deadbeef, usize::MAX - 1, usize::MAX])
        {
            let positive = affine(W(0), W(3), &[s, s + W(1), s - W(1), s + W(2)], n);
            let negative = affine(W(17), W(6), &[-s, W(-7)], n);
            unsafe {
                assert_eq!(W(feedback(seed, n)), positive, "seed={seed}, n={n}");
                assert_eq!(W(offset_feedback(n, seed)), negative, "seed={seed}, n={n}");
            }
        }
    }
    // At seed zero, after three steps the six-state cycle starts at 6.
    // Include high bits that change n % 6 even when the low word is zero.
    for n in [1usize << 32, 1usize << 63, usize::MAX - 1, usize::MAX] {
        let expected = [6, 1, 1, -10, -5, -5][(n - 3) % 6];
        assert_eq!(unsafe { swing(0, n) }, expected);
    }
}

fn main() {
    if std::env::args().any(|a| a == "--short") {
        let data = vec![42i32; 16392];
        let a = View(data.as_ptr(), 16384);
        let b = View(data[8..].as_ptr(), 16383);
        // Valid views with a one-vector overlap distance. The second
        // descriptor is deliberately shorter than the first by one.
        std::hint::black_box(unsafe { dot(&a, &b) });
        return;
    }
    // A missed optimization must fail the test instead of interpreting
    // usize::MAX loop iterations. Limit only the recurrence checks.
    let (send, receive) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        recurrences();
        send.send(()).unwrap();
    });
    receive
        .recv_timeout(std::time::Duration::from_secs(30))
        .unwrap();
    let edges = [
        i32::MIN,
        i32::MIN + 1,
        -2,
        -1,
        0,
        1,
        2,
        i32::MAX - 1,
        i32::MAX,
    ];
    for x in edges {
        for y in edges {
            for n in (0..65).chain([
                1usize << 32,
                1usize << 63,
                usize::MAX - 3,
                usize::MAX - 2,
                usize::MAX - 1,
                usize::MAX,
            ]) {
                check(x, y, n);
            }
        }
    }
    let mut state = 17u64;
    let mut values = Vec::with_capacity(65568);
    for _ in 0..65568 {
        state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
        check(state as i32, (state >> 32) as i32, state as usize);
        values.push(state as i32);
    }
    for start in 0..16 {
        for n in (0..=520).chain([1023, 1024, 1025, 4095, 4096, 65535, 65536]) {
            let data = &values[start..start + n];
            let expected = data.iter().copied().fold(0i32, i32::wrapping_add);
            let v = View(data.as_ptr(), data.len());
            // The view remains live and immutable during both calls.
            unsafe {
                assert_eq!(sum(&v), expected, "start={start}, n={n}");
                assert_eq!(
                    difference(&v),
                    23i32.wrapping_sub(expected),
                    "start={start}, n={n}"
                );
            }
        }
    }
    // Every distance is in i32 elements. Exercise both address orders,
    // sub-vector gaps, adjacent slices, unrelated storage and exact overlap.
    let separate: Vec<_> = values.iter().rev().copied().collect();
    for offset in 0..8 {
        let start = 32 + offset;
        for lag in [-24, -17, -16, -9, -8, -7, -1, 0, 1, 7, 8, 9, 16, 17, 24] {
            let next = (start as i32 + lag) as usize;
            // Straddle the eight-batch threshold after any alignment prefix
            // and exercise every possible remainder of a 64-element batch.
            for n in (0..=135).chain(246..=271).chain(510..=583).chain([
                4095, 4096, 4097, 8191, 8192, 8193, 8199, 8200, 8255, 8256, 16387,
            ]) {
                let a = &values[start..start + n];
                let v = View(a.as_ptr(), n);
                for b in [&values[next..next + n + 1], &separate[next..next + n]] {
                    let w = View(b.as_ptr(), b.len());
                    let expected = a
                        .iter()
                        .zip(b)
                        .fold(0i32, |s, (&x, &y)| s.wrapping_add(x.wrapping_mul(y)));
                    // The descriptors are live for the duration of the call.
                    assert_eq!(
                        unsafe { dot(&v, &w) },
                        expected,
                        "offset={offset} lag={lag} n={n}"
                    );
                }
            }
        }
    }
}
