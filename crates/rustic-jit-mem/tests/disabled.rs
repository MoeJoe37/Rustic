//! The process switch is irrevocable, so it is tested in its own process.

use rustic_jit_mem::{
    ExecutableCode, Layout, MemError, Unavailable, availability, disable_for_process, native_target,
};

#[test]
fn disabling_the_jit_refuses_every_later_mapping() {
    let layout = Layout {
        frame_slots: 0,
        scratch_slots: 0,
    };
    let before = availability();
    assert_eq!(before, native_target());
    disable_for_process();
    assert_eq!(availability(), Err(Unavailable::DisabledForProcess));
    // A `ret` (x86-64) would be harmless, but nothing is mapped at all.
    assert_eq!(
        ExecutableCode::new(&[0xc3], &[0], layout).unwrap_err(),
        MemError::Unavailable(Unavailable::DisabledForProcess)
    );
    // What the build targets does not change.
    assert_eq!(native_target(), before);
}
