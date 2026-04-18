// Rust port of diverge.c with an intentional bug on the n=4 call.

#[inline(never)]
#[no_mangle]
pub extern "C" fn helper(n: i32) -> i32 {
    // Same as C when n==5 (returns 10). Diverges when n==4 (returns 12 instead of 8).
    if n == 4 { n * 3 } else { n * 2 }
}

#[inline(never)]
#[no_mangle]
pub extern "C" fn compute(n: i32) -> i32 {
    let a = helper(n);
    let b = helper(n - 1);
    a + b
}

fn main() {
    let r = compute(5);
    println!("{}", r);
}
