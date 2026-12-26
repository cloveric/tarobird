// Single Web Worker owns this instance. Avoid a second full-file buffer.
use sha2::{Digest, Sha256};
use std::cell::RefCell;
thread_local! {
    static STATE: RefCell<Sha256> = RefCell::new(Sha256::new());
    static INPUT: RefCell<Vec<u8>> = RefCell::new(vec![0; 256 * 1024]);
}
#[no_mangle]
pub extern "C" fn input() -> *mut u8 {
    INPUT.with(|buf| buf.borrow_mut().as_mut_ptr())
}
#[no_mangle]
pub extern "C" fn absorb(n: usize) {
    INPUT.with(|buf| STATE.with(|hash| hash.borrow_mut().update(&buf.borrow()[..n])));
}
#[no_mangle]
pub extern "C" fn finish() {
    let digest = STATE.with(|hash| hash.borrow_mut().finalize_reset());
    INPUT.with(|buf| buf.borrow_mut()[..32].copy_from_slice(&digest));
}
