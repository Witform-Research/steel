//! Host for examples/fusion.stl. Build with --cfg training to collect a
//! histogram, or link a normal or specialized object to check the results.
use std::hint::black_box;
use std::time::Instant;

#[repr(C)]
struct View(*const i32, usize);

impl View {
    fn new(values: &[i32]) -> Self {
        Self(values.as_ptr(), values.len())
    }
}

unsafe extern "C" {
    fn adjacent(a: &View) -> i32;
    fn scaled(a: &View) -> i32;
    fn combined(a: &View) -> i32;
    fn nested(a: &View) -> i32;
    fn paired(a: &View, b: &View) -> i32;
    fn recurrence(seed: i32, n: usize) -> i32;
}

#[cfg(training)]
mod training {
    use std::collections::BTreeMap;
    use std::sync::Mutex;

    static COUNTS: Mutex<BTreeMap<(String, usize), u64>> = Mutex::new(BTreeMap::new());

    #[unsafe(no_mangle)]
    unsafe extern "C" fn __steel_profile_v1(ptr: *const u8, size: usize, n: usize) {
        // Instrumentation provides a static UTF-8 symbol for this call.
        let bytes = unsafe { std::slice::from_raw_parts(ptr, size) };
        let name = String::from_utf8_lossy(bytes).into_owned();
        *COUNTS.lock().unwrap().entry((name, n)).or_default() += 1;
    }

    pub fn print() {
        println!("steel-pgo-v1");
        for ((name, n), count) in COUNTS.lock().unwrap().iter() {
            println!("{name} {n} {count}");
        }
    }
}

fn check(values: &[i32], seed: i32) {
    let view = View::new(values);
    let sum = values.iter().fold(3i32, |s, &x| s.wrapping_add(x));
    let squares = values
        .iter()
        .fold(0i32, |s, &x| s.wrapping_add(x.wrapping_mul(x)));
    let series = [
        seed,
        seed.wrapping_add(1),
        seed.wrapping_sub(1),
        seed.wrapping_add(2),
    ];
    let state = (0..values.len()).fold(13i32, |s, i| s.wrapping_mul(3).wrapping_add(series[i % 4]));
    // All descriptors refer to the live input slice, including the empty case.
    unsafe {
        let expected = sum.wrapping_add(squares).wrapping_add(7);
        assert_eq!(adjacent(&view), expected);
        assert_eq!(
            scaled(&view),
            sum.wrapping_mul(3).wrapping_add(10).wrapping_sub(squares)
        );
        assert_eq!(combined(&view), expected);
        assert_eq!(nested(&view), squares.wrapping_add(7));
        assert_eq!(paired(&view, &view), 11i32.wrapping_sub(squares));
        assert_eq!(recurrence(seed, values.len()), state);
    }
}

fn time(mut call: impl FnMut(i32) -> i32, reps: i32) -> f64 {
    let mut samples = [0.; 11];
    for s in &mut samples {
        let start = Instant::now();
        let mut result = 0i32;
        for i in 0..reps {
            result = result.wrapping_add(call(black_box(i)));
        }
        black_box(result);
        *s = start.elapsed().as_secs_f64() * 1e9 / f64::from(reps);
    }
    samples.sort_by(f64::total_cmp);
    samples[5]
}

fn main() {
    let data: Vec<_> = (0..65544i32)
        .map(|i| match i % 11 {
            0 => i32::MIN,
            1 => i32::MAX,
            _ => i.wrapping_mul(34563821),
        })
        .collect();
    if cfg!(training) {
        for i in 0..40 {
            let n = if i % 10 == 0 { 17 } else { 32 };
            check(&data[i..i + n], i as i32 - 20);
        }
        #[cfg(training)]
        training::print();
        return;
    }
    if std::env::args().any(|a| a == "--trap") {
        // Both descriptors are valid. The second is too short for the loop.
        black_box(unsafe { paired(&View::new(&data[..32]), &View::new(&data[..31])) });
        return;
    }
    for offset in 0..8 {
        for n in (0..=260).chain([4096, 65536]) {
            check(&data[offset..offset + n], data[offset]);
        }
    }
    // The two streams may overlap, have different alignments or occur in
    // either address order. Check the full-batch cursor and the tail.
    for i in 0..8 {
        for j in 0..8 {
            for n in [8, 16, 32, 63, 64, 65, 127, 256, 257, 4097] {
                let (a, b) = (&data[i..i + n], &data[j..j + n]);
                let expected = a
                    .iter()
                    .zip(b)
                    .fold(11i32, |s, (&x, &y)| s.wrapping_sub(x.wrapping_mul(y)));
                assert_eq!(unsafe { paired(&View::new(a), &View::new(b)) }, expected);
            }
        }
    }
    if std::env::args().any(|a| a == "--time") {
        println!("length  adjacent  combined    nested    paired  recurrence   ns/call");
        for n in [17, 32, 128, 4096, 65536] {
            let view = View::new(&data[1..=n]);
            let reps = (16777216 / n).clamp(1024, 1000000) as i32;
            unsafe {
                println!(
                    "{n:6} {:9.2} {:9.2} {:9.2} {:9.2} {:11.2}",
                    time(|_| adjacent(black_box(&view)), reps),
                    time(|_| combined(black_box(&view)), reps),
                    time(|_| nested(black_box(&view)), reps),
                    time(|_| paired(black_box(&view), black_box(&view)), reps),
                    time(|i| recurrence(i, black_box(n)), 1000000)
                );
            }
        }
    }
}
