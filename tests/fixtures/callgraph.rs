// Call-graph divergence: entry() calls branch_b here instead of branch_a.

#[inline(never)]
#[no_mangle]
pub extern "C" fn leaf(n: i32) -> i32 {
    n + 1
}

#[inline(never)]
#[no_mangle]
pub extern "C" fn branch_a(n: i32) -> i32 {
    leaf(n)
}

#[inline(never)]
#[no_mangle]
pub extern "C" fn branch_b(n: i32) -> i32 {
    leaf(n)
}

#[inline(never)]
#[no_mangle]
pub extern "C" fn entry(n: i32) -> i32 {
    branch_b(n) // divergence: C version calls branch_a
}

fn main() {
    println!("{}", entry(3));
}
