//! Hand-assembled code exercising the boundary. Encodings were produced
//! with `llvm-mc` and are spelled out next to their assembly.

use super::*;

/// Held by every test that maps code, so a mapping freed by one test is
/// not reused by another before `pages_are_read_execute_only` looks.
static MAPS: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn maps_lock() -> std::sync::MutexGuard<'static, ()> {
    MAPS.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

const SUM: u32 = 16;
const HOOK: u32 = 64;

/// A code unit with a prologue, a `frame[0] += scratch[0]` entry at
/// [`SUM`] returning the sum, and an entry at [`HOOK`] that calls hook 1
/// with (5, 7, 9) and returns its result.
fn test_code() -> Option<Vec<u8>> {
    let (arch, abi) = native_target().ok()?;
    let mut code = vec![0u8; 128];
    let mut put = |at: u32, bytes: &[u8]| {
        code[at as usize..at as usize + bytes.len()].copy_from_slice(bytes);
    };
    match (arch, abi) {
        (Arch::X64, Abi::SysV64) => {
            put(0, &[0xff, 0xe1]); // jmp rcx
            put(
                SUM,
                &[
                    0x48, 0x8b, 0x07, // mov rax, [rdi]
                    0x48, 0x03, 0x06, // add rax, [rsi]
                    0x48, 0x89, 0x07, // mov [rdi], rax
                    0xc3, // ret
                ],
            );
            put(
                HOOK,
                &[
                    0x48, 0x83, 0xec, 0x08, // sub rsp, 8
                    0x48, 0xc7, 0x42, 0x08, 0x01, 0x00, 0x00, 0x00, // mov qword [rdx+8], 1
                    0x48, 0x89, 0xd7, // mov rdi, rdx
                    0xbe, 0x05, 0x00, 0x00, 0x00, // mov esi, 5
                    0xba, 0x07, 0x00, 0x00, 0x00, // mov edx, 7
                    0xb9, 0x09, 0x00, 0x00, 0x00, // mov ecx, 9
                    0xff, 0x17, // call [rdi]
                    0x48, 0x83, 0xc4, 0x08, // add rsp, 8
                    0xc3, // ret
                ],
            );
        }
        (Arch::X64, _) => {
            put(0, &[0x41, 0xff, 0xe1]); // jmp r9
            put(
                SUM,
                &[
                    0x48, 0x8b, 0x01, // mov rax, [rcx]
                    0x48, 0x03, 0x02, // add rax, [rdx]
                    0x48, 0x89, 0x01, // mov [rcx], rax
                    0xc3, // ret
                ],
            );
            put(
                HOOK,
                &[
                    0x48, 0x83, 0xec, 0x28, // sub rsp, 40
                    0x49, 0xc7, 0x40, 0x08, 0x01, 0x00, 0x00, 0x00, // mov qword [r8+8], 1
                    0x4c, 0x89, 0xc1, // mov rcx, r8
                    0xba, 0x05, 0x00, 0x00, 0x00, // mov edx, 5
                    0x41, 0xb8, 0x07, 0x00, 0x00, 0x00, // mov r8d, 7
                    0x41, 0xb9, 0x09, 0x00, 0x00, 0x00, // mov r9d, 9
                    0xff, 0x11, // call [rcx]
                    0x48, 0x83, 0xc4, 0x28, // add rsp, 40
                    0xc3, // ret
                ],
            );
        }
        (Arch::Arm64, _) => {
            let words = |at: u32, words: &[u32]| {
                words
                    .iter()
                    .enumerate()
                    .map(|(i, w)| (at + 4 * i as u32, w.to_le_bytes()))
                    .collect::<Vec<_>>()
            };
            let mut all = words(0, &[0xd503245f, 0xd61f0060]); // bti c; br x3
            all.extend(words(
                SUM,
                &[
                    0xd503249f, // bti j
                    0xf9400008, // ldr x8, [x0]
                    0xf9400029, // ldr x9, [x1]
                    0x8b090108, // add x8, x8, x9
                    0xf9000008, // str x8, [x0]
                    0xaa0803e0, // mov x0, x8
                    0xd65f03c0, // ret
                ],
            ));
            all.extend(words(
                HOOK,
                &[
                    0xd503249f, // bti j
                    0xd503233f, // paciasp
                    0xa9bf7bfd, // stp x29, x30, [sp, #-16]!
                    0x910003fd, // mov x29, sp
                    0xd2800028, // mov x8, #1
                    0xf9000448, // str x8, [x2, #8]
                    0xaa0203e0, // mov x0, x2
                    0xd28000a1, // mov x1, #5
                    0xd28000e2, // mov x2, #7
                    0xd2800123, // mov x3, #9
                    0xf9400010, // ldr x16, [x0]
                    0xd63f0200, // blr x16
                    0xa8c17bfd, // ldp x29, x30, [sp], #16
                    0xd50323bf, // autiasp
                    0xd65f03c0, // ret
                ],
            ));
            for (at, bytes) in all {
                put(at, &bytes);
            }
        }
    }
    Some(code)
}

fn layout() -> Layout {
    Layout {
        frame_slots: 1,
        scratch_slots: 1,
    }
}

fn digits(_: &mut u32, a: u64, b: u64, c: u64) -> u64 {
    a * 100 + b * 10 + c
}

fn count(calls: &mut u32, _: u64, _: u64, _: u64) -> u64 {
    *calls += 1;
    0
}

fn boom(_: &mut u32, _: u64, _: u64, _: u64) -> u64 {
    panic!("hook failure");
}

#[test]
fn availability_matches_the_build() {
    let target = native_target();
    if cfg!(any(target_arch = "x86_64", target_arch = "aarch64"))
        && cfg!(any(
            target_os = "linux",
            target_os = "macos",
            target_os = "windows",
            target_os = "android"
        ))
    {
        assert!(target.is_ok(), "{target:?}");
    } else {
        assert!(target.is_err());
        assert!(ExecutableCode::new(&[0xc3], &[0], layout()).is_err());
    }
}

#[test]
fn runs_code_and_checks_buffers() {
    let _maps = maps_lock();
    let Some(code) = test_code() else { return };
    let unit = ExecutableCode::new(&code, &[SUM, HOOK], layout()).expect("maps code");
    assert_eq!(unit.code_len(), code.len());
    assert!(unit.mapped_bytes() >= code.len());
    let mut frame = [40u64];
    let mut scratch = [2u64];
    let result = unit.call(0, &mut frame, &mut scratch, &mut 0u32, &[]);
    assert_eq!(result, Ok(42));
    assert_eq!(frame, [42]);
    assert_eq!(
        unit.call(2, &mut frame, &mut scratch, &mut 0u32, &[]),
        Err(CallError::NoEntry)
    );
    assert_eq!(
        unit.call(0, &mut [], &mut scratch, &mut 0u32, &[]),
        Err(CallError::Layout)
    );
    assert_eq!(
        unit.call(0, &mut frame, &mut [], &mut 0u32, &[]),
        Err(CallError::Layout)
    );
}

#[test]
fn hooks_receive_the_context_and_operands() {
    let _maps = maps_lock();
    let Some(code) = test_code() else { return };
    let unit = ExecutableCode::new(&code, &[SUM, HOOK], layout()).expect("maps code");
    let mut calls = 0u32;
    let hooks: [Hook<u32>; 2] = [count, digits];
    let result = unit.call(1, &mut [0], &mut [0], &mut calls, &hooks);
    assert_eq!(result, Ok(579));
    let hooks: [Hook<u32>; 2] = [digits, count];
    assert_eq!(unit.call(1, &mut [0], &mut [0], &mut calls, &hooks), Ok(0));
    assert_eq!(calls, 1);
    // Hook 1 does not exist: the code sees the failure value.
    let hooks: [Hook<u32>; 1] = [count];
    assert_eq!(
        unit.call(1, &mut [0], &mut [0], &mut calls, &hooks),
        Ok(HOOK_FAILED)
    );
    assert_eq!(calls, 1);
}

#[test]
fn a_panicking_hook_resumes_after_the_code_returns() {
    let _maps = maps_lock();
    let Some(code) = test_code() else { return };
    let unit = ExecutableCode::new(&code, &[SUM, HOOK], layout()).expect("maps code");
    let hooks: [Hook<u32>; 2] = [count, boom];
    let outcome = std::panic::catch_unwind(AssertUnwindSafe(|| {
        unit.call(1, &mut [0], &mut [0], &mut 0u32, &hooks)
    }));
    assert!(outcome.is_err());
    // The unit still works.
    assert_eq!(unit.call(0, &mut [1], &mut [2], &mut 0u32, &[]), Ok(3));
}

#[test]
fn rejects_bad_sizes_and_entries() {
    let _maps = maps_lock();
    if native_target().is_err() {
        return;
    }
    assert_eq!(
        ExecutableCode::new(&[], &[], layout()).unwrap_err(),
        MemError::BadSize
    );
    assert_eq!(
        ExecutableCode::new(&[0; 8], &[8], layout()).unwrap_err(),
        MemError::BadEntry
    );
    assert_eq!(
        ExecutableCode::new(&vec![0; MAX_CODE_BYTES + 1], &[], layout()).unwrap_err(),
        MemError::BadSize
    );
}

/// The pages are read-execute and never writable (W^X), as the kernel
/// reports them.
#[cfg(target_os = "linux")]
#[test]
fn pages_are_read_execute_only() {
    let _maps = maps_lock();
    let Some(code) = test_code() else { return };
    let unit = ExecutableCode::new(&code, &[SUM, HOOK], layout()).expect("maps code");
    let maps = std::fs::read_to_string("/proc/self/maps").expect("maps");
    let start = unit.address();
    let line = maps
        .lines()
        .find(|line| {
            let range = line.split_whitespace().next().unwrap_or("");
            let (low, high) = range.split_once('-').unwrap_or(("0", "0"));
            let low = usize::from_str_radix(low, 16).unwrap_or(0);
            let high = usize::from_str_radix(high, 16).unwrap_or(0);
            low <= start && start < high
        })
        .expect("the mapping is listed");
    let perms = line.split_whitespace().nth(1).expect("permissions");
    assert_eq!(&perms[..3], "r-x", "{line}");
    drop(unit);
    let maps = std::fs::read_to_string("/proc/self/maps").expect("maps");
    assert!(
        !maps
            .lines()
            .any(|line| line.starts_with(&format!("{start:x}-"))),
        "unmapped on drop"
    );
}
