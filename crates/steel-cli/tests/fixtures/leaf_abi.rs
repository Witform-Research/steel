use std::num::Wrapping as W;

#[repr(C)]
struct View(*const i32, usize);

unsafe extern "C" {
    fn score(x: i32, y: i32) -> i32;
    fn reverse(x: i32, y: i32) -> i32;
    fn equal(x: i32, y: i32) -> i32;
    fn unequal(x: i32, y: i32) -> i32;
    fn same(x: i32) -> i32;
    fn plain(seed: i32, n: usize) -> i32;
    fn offset(seed: i32, n: usize) -> i32;
    fn large(seed: i32, n: usize) -> i32;
    fn sum(a: &View) -> i32;
    fn difference(a: &View) -> i32;
}

fn check(x: i32, y: i32, n: usize) {
    let (a, b) = (W(x), W(y));
    let cycle = a * W(n as i32) + W(2) * W((n / 4) as i32) + W(i32::from(n % 4 == 2));
    // All scalar inputs, including the extrema, are legal at this ABI.
    unsafe {
        assert_eq!(
            W(score(x, y)),
            if x < y { a * W(3) + b } else { a - b * W(2) }
        );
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
        assert_eq!(W(plain(x, n)), cycle);
        assert_eq!(W(offset(x, n)), cycle + W(37));
        assert_eq!(W(large(x, n)), cycle + W(i32::MAX));
    }
}

fn main() {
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
}
