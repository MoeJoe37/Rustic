//! The executable-memory boundary of Rustic's JavaScript JIT (ADR 0117).
//!
//! Rustic forbids `unsafe` code everywhere except a few audited adapters.
//! A JIT needs two things safe Rust cannot express: memory the processor
//! may execute, and a call into machine code. This crate is the whole of
//! that boundary, and it exposes only:
//!
//! - [`ExecutableCode::new`]: map pages read-write, copy finished machine
//!   code in, flip them to read-execute and flush the instruction cache.
//!   Pages are never writable and executable at once (W^X): the
//!   read-write window closes before the constructor returns, and no API
//!   reopens it. On Apple ARM64 the pages are `MAP_JIT` and the
//!   per-thread `pthread_jit_write_protect_np` switch provides the same
//!   guarantee.
//! - [`ExecutableCode::call`]: enter the code through **one** typed
//!   signature with two bounds-checked `u64` buffers (the interpreter
//!   frame and a scratch area) and a table of typed Rust hooks the code
//!   may call back through a trampoline. A hook that panics does not
//!   unwind through machine code: the panic is caught, the code is told
//!   the hook failed ([`HOOK_FAILED`]) and the panic resumes once the code
//!   has returned.
//! - Dropping the code unmaps it.
//! - [`availability`] and [`disable_for_process`]: the platform policy.
//!   The JIT exists for x86-64 and ARM64 on Linux, Android, macOS and
//!   Windows. iOS/iPadOS (no JIT entitlement), 32-bit ARM and x86,
//!   RISC-V, s390x and every other target run interpreter-only, and a
//!   locked-down process can turn the JIT off irrevocably before its
//!   sandbox is entered.
//!
//! # The code contract
//!
//! Safe Rust cannot check machine code, so the bytes given to
//! [`ExecutableCode::new`] are trusted to follow this contract. Rustic's
//! own code generator (`rustic-jit`, safe Rust) is the only producer, and
//! it is part of the trusted base exactly as the interpreter is:
//!
//! 1. Offset 0 is the **prologue**, called as
//!    `extern "C" fn(frame: *mut u64, scratch: *mut u64, env: *mut c_void,
//!    target: *const u8) -> u64` with the platform's C calling convention.
//!    It saves what that convention requires, then jumps to `target`, which
//!    is always one of the declared entry offsets.
//! 2. The code reads and writes only `frame[0 .. layout.frame_slots]`,
//!    `scratch[0 .. layout.scratch_slots]`, its own stack frame, and the
//!    hook environment: it loads the trampoline pointer at
//!    [`HOOK_ENV_TRAMPOLINE`] and stores a hook index at
//!    [`HOOK_ENV_SELECTOR`]. It may read its own code (constant tables).
//! 3. It calls nothing but the trampoline, as
//!    `trampoline(env, a, b, c) -> u64` with `env` exactly as it received
//!    it, and keeps no `frame` value in a register across that call that it
//!    does not reload (hooks never see or move the frame).
//! 4. It returns to its caller with the stack and callee-saved registers
//!    restored. On ARM64 the prologue starts with `bti c` and every entry
//!    with `bti j`, and a prologue that saves the link register signs it
//!    (`paciasp`/`autiasp`); these are hint-space instructions, no-ops on
//!    processors without BTI or pointer authentication.
//!
//! [`ExecutableCode::call`] checks the entry index and both buffer lengths
//! against what the code was built for before it enters.

use std::any::Any;
use std::ffi::c_void;
use std::fmt;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::sync::atomic::{AtomicBool, Ordering};

mod os;

/// What a hook call returns when the hook index is out of range or the
/// hook panicked. It is the bit pattern of no JavaScript value in
/// Rustic's NaN-boxing (ADR 0015: tag `0xFFFF` with a payload that is
/// neither the uninitialized marker nor a BigInt), so generated code can
/// treat it as "the fast path did not apply".
pub const HOOK_FAILED: u64 = 0xFFFF_0000_0000_0002;

/// Byte offset of the trampoline pointer in the hook environment.
pub const HOOK_ENV_TRAMPOLINE: i32 = 0;

/// Byte offset of the hook index the code stores before each call.
pub const HOOK_ENV_SELECTOR: i32 = 8;

/// Largest code unit this crate maps.
pub const MAX_CODE_BYTES: usize = 16 << 20;

/// An instruction set the JIT generates code for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Arch {
    /// x86-64 (AMD64).
    X64,
    /// AArch64 (ARMv8-A and later).
    Arm64,
}

/// The calling convention of the prologue on this target.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Abi {
    /// System V AMD64 (Linux, Android, macOS).
    SysV64,
    /// Microsoft x64 (Windows).
    Win64,
    /// AAPCS64 (every ARM64 target; Apple and Windows also reserve x18,
    /// which generated code never touches anywhere).
    Aapcs64,
}

/// Why the JIT cannot run in this process.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unavailable {
    /// No code generator for this instruction set (32-bit ARM and x86,
    /// RISC-V, s390x, ...): interpreter only.
    Architecture,
    /// The operating system does not let this process create executable
    /// pages (iOS/iPadOS without the browser-engine JIT entitlement) or
    /// the boundary has no implementation for it.
    Platform(&'static str),
    /// [`disable_for_process`] ran.
    DisabledForProcess,
}

impl fmt::Display for Unavailable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Unavailable::Architecture => f.write_str("no JIT for this instruction set"),
            Unavailable::Platform(why) => write!(f, "no JIT on this platform: {why}"),
            Unavailable::DisabledForProcess => f.write_str("the JIT is disabled for this process"),
        }
    }
}

static DISABLED: AtomicBool = AtomicBool::new(false);

/// Turn the JIT off for the rest of this process: every later
/// [`ExecutableCode::new`] fails. Code already mapped keeps working until
/// it is dropped. A renderer whose sandbox must refuse executable mappings
/// calls this before entering it.
pub fn disable_for_process() {
    DISABLED.store(true, Ordering::SeqCst);
}

/// The instruction set and calling convention generated code must use
/// here, or why there is none.
pub fn availability() -> Result<(Arch, Abi), Unavailable> {
    if DISABLED.load(Ordering::SeqCst) {
        return Err(Unavailable::DisabledForProcess);
    }
    native_target()
}

/// [`availability`] without the process switch: what this build targets.
pub fn native_target() -> Result<(Arch, Abi), Unavailable> {
    if cfg!(any(
        target_os = "ios",
        target_os = "tvos",
        target_os = "visionos"
    )) {
        return Err(Unavailable::Platform(
            "iOS and iPadOS need the browser-engine JIT entitlement",
        ));
    }
    if !cfg!(any(
        target_os = "linux",
        target_os = "android",
        target_os = "macos",
        target_os = "windows"
    )) {
        return Err(Unavailable::Platform("no executable-memory adapter"));
    }
    if cfg!(target_arch = "x86_64") {
        if cfg!(windows) {
            Ok((Arch::X64, Abi::Win64))
        } else {
            Ok((Arch::X64, Abi::SysV64))
        }
    } else if cfg!(target_arch = "aarch64") {
        Ok((Arch::Arm64, Abi::Aapcs64))
    } else {
        Err(Unavailable::Architecture)
    }
}

/// Why code could not be mapped.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MemError {
    /// See [`Unavailable`].
    Unavailable(Unavailable),
    /// No code, or more than [`MAX_CODE_BYTES`].
    BadSize,
    /// An entry offset outside the code.
    BadEntry,
    /// The operating system refused (the call and its error number).
    Os {
        /// Which call failed.
        call: &'static str,
        /// `errno` or `GetLastError`.
        code: i32,
    },
}

impl fmt::Display for MemError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            MemError::Unavailable(why) => why.fmt(f),
            MemError::BadSize => f.write_str("code size out of range"),
            MemError::BadEntry => f.write_str("entry offset outside the code"),
            MemError::Os { call, code } => write!(f, "{call} failed with error {code}"),
        }
    }
}

impl std::error::Error for MemError {}

/// Why a call did not enter the code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CallError {
    /// No entry with that index.
    NoEntry,
    /// A buffer is shorter than the code was built for.
    Layout,
}

/// What the code may address: the lengths it was generated for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Layout {
    /// `u64` slots of the frame buffer the code reads and writes.
    pub frame_slots: usize,
    /// `u64` slots of the scratch buffer.
    pub scratch_slots: usize,
}

/// A Rust function generated code may call: it gets the context of the
/// call and three operands, and returns one `u64`.
pub type Hook<C> = fn(&mut C, u64, u64, u64) -> u64;

/// What the code receives as `env`. The first two fields are at the
/// offsets the contract names.
#[repr(C)]
struct HookEnv<C> {
    trampoline: extern "C" fn(*mut HookEnv<C>, u64, u64, u64) -> u64,
    selector: u64,
    ctx: *mut C,
    hooks: *const Hook<C>,
    hooks_len: usize,
    panic: Option<Box<dyn Any + Send + 'static>>,
}

#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(std::mem::offset_of!(HookEnv<()>, trampoline) == HOOK_ENV_TRAMPOLINE as usize);
    assert!(std::mem::offset_of!(HookEnv<()>, selector) == HOOK_ENV_SELECTOR as usize);
};

/// The one function generated code calls: run hook `env.selector`.
extern "C" fn trampoline<C>(env: *mut HookEnv<C>, a: u64, b: u64, c: u64) -> u64 {
    #[allow(
        unsafe_code,
        reason = "ADR 0117: generated code hands back the environment `call` gave it"
    )]
    // SAFETY: by contract rule 3 the code passes `env` unchanged; it
    // points at the `HookEnv` on the stack of `ExecutableCode::call`, which
    // is still running and does not touch it until the code returns.
    let env = unsafe { &mut *env };
    if env.panic.is_some() {
        return HOOK_FAILED;
    }
    #[allow(
        unsafe_code,
        reason = "ADR 0117: the hook table is a slice borrowed for the whole call"
    )]
    // SAFETY: `hooks` and `hooks_len` come from a `&[Hook<C>]` that
    // `call` borrows until it returns.
    let hooks = unsafe { std::slice::from_raw_parts(env.hooks, env.hooks_len) };
    let Some(&hook) = usize::try_from(env.selector)
        .ok()
        .and_then(|index| hooks.get(index))
    else {
        return HOOK_FAILED;
    };
    #[allow(
        unsafe_code,
        reason = "ADR 0117: the context is the exclusive borrow `call` holds"
    )]
    // SAFETY: `ctx` comes from the `&mut C` that `call` holds for the whole
    // call and does not use meanwhile; hooks do not nest, so this is the
    // only reference while the hook runs.
    let ctx = unsafe { &mut *env.ctx };
    match catch_unwind(AssertUnwindSafe(|| hook(ctx, a, b, c))) {
        Ok(value) => value,
        Err(payload) => {
            env.panic = Some(payload);
            HOOK_FAILED
        }
    }
}

/// The prologue's signature (contract rule 1).
type Entry = extern "C" fn(*mut u64, *mut u64, *mut c_void, *const u8) -> u64;

/// Finished machine code in read-execute pages.
pub struct ExecutableCode {
    region: os::Region,
    code_len: usize,
    entries: Box<[u32]>,
    layout: Layout,
}

impl fmt::Debug for ExecutableCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ExecutableCode")
            .field("code_len", &self.code_len)
            .field("mapped", &self.region.len())
            .field("entries", &self.entries.len())
            .field("layout", &self.layout)
            .finish()
    }
}

impl ExecutableCode {
    /// Map `code` (which must follow the crate's code contract) as
    /// executable, with the given entry offsets into it.
    pub fn new(code: &[u8], entries: &[u32], layout: Layout) -> Result<Self, MemError> {
        availability().map_err(MemError::Unavailable)?;
        if code.is_empty() || code.len() > MAX_CODE_BYTES {
            return Err(MemError::BadSize);
        }
        if entries.iter().any(|&e| e as usize >= code.len()) {
            return Err(MemError::BadEntry);
        }
        let region = os::Region::with_code(code)?;
        Ok(Self {
            region,
            code_len: code.len(),
            entries: entries.into(),
            layout,
        })
    }

    /// Bytes of machine code.
    pub fn code_len(&self) -> usize {
        self.code_len
    }

    /// Bytes mapped (whole pages).
    pub fn mapped_bytes(&self) -> usize {
        self.region.len()
    }

    /// The number of entries.
    pub fn entry_count(&self) -> usize {
        self.entries.len()
    }

    /// The layout the code was built for.
    pub fn layout(&self) -> Layout {
        self.layout
    }

    /// Where the code starts, for tests that inspect the mapping.
    pub fn address(&self) -> usize {
        self.region.base() as usize
    }

    /// Run the code from entry `entry` with the frame and scratch buffers;
    /// it may call `hooks[i]` with `ctx`. Returns what the code returns.
    pub fn call<C>(
        &self,
        entry: usize,
        frame: &mut [u64],
        scratch: &mut [u64],
        ctx: &mut C,
        hooks: &[Hook<C>],
    ) -> Result<u64, CallError> {
        let offset = *self.entries.get(entry).ok_or(CallError::NoEntry)?;
        if frame.len() < self.layout.frame_slots || scratch.len() < self.layout.scratch_slots {
            return Err(CallError::Layout);
        }
        let mut env = HookEnv::<C> {
            trampoline: trampoline::<C>,
            selector: 0,
            ctx: std::ptr::from_mut(ctx),
            hooks: hooks.as_ptr(),
            hooks_len: hooks.len(),
            panic: None,
        };
        let base = self.region.base();
        #[allow(
            unsafe_code,
            reason = "ADR 0117: entering generated code is the boundary's purpose"
        )]
        // SAFETY: `base` is the start of a live read-execute mapping that
        // holds code following the crate contract, whose offset 0 is a
        // prologue with exactly the `Entry` signature and calling
        // convention. The mapping outlives the call (`self` is borrowed).
        let prologue = unsafe { std::mem::transmute::<*const u8, Entry>(base) };
        let target = base.wrapping_add(offset as usize);
        let result = prologue(
            frame.as_mut_ptr(),
            scratch.as_mut_ptr(),
            (&raw mut env).cast::<c_void>(),
            target,
        );
        if let Some(payload) = env.panic.take() {
            resume_unwind(payload);
        }
        Ok(result)
    }
}

#[cfg(test)]
mod tests;
