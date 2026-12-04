//! The operating-system half of the boundary: map, protect, flush and
//! unmap pages (ADR 0117). Every `unsafe` block performs one call and
//! states why it is sound.

#[cfg(not(any(
    all(
        any(target_arch = "x86_64", target_arch = "aarch64"),
        any(target_os = "linux", target_os = "android", target_os = "macos")
    ),
    all(any(target_arch = "x86_64", target_arch = "aarch64"), windows)
)))]
use crate::{MemError, Unavailable};

/// Pages holding finished code, read-execute from construction to drop.
pub(crate) struct Region {
    /// Start of the mapping.
    base: *mut u8,
    /// Mapped length in bytes.
    len: usize,
}

impl Region {
    pub(crate) fn base(&self) -> *const u8 {
        self.base
    }

    pub(crate) fn len(&self) -> usize {
        self.len
    }
}

fn round_up(len: usize, page: usize) -> Option<usize> {
    len.checked_add(page - 1).map(|n| n / page * page)
}

// ---- Unix: Linux, Android, macOS ----------------------------------------

#[cfg(all(
    any(target_arch = "x86_64", target_arch = "aarch64"),
    any(target_os = "linux", target_os = "android", target_os = "macos")
))]
#[allow(unsafe_code, reason = "ADR 0117: mmap, mprotect and munmap")]
mod imp {
    use super::{Region, round_up};
    use crate::MemError;

    fn errno() -> i32 {
        std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
    }

    fn page_size() -> usize {
        // SAFETY: sysconf reads a constant system parameter.
        let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
        usize::try_from(page)
            .ok()
            .filter(|p| p.is_power_of_two())
            .unwrap_or(4096)
    }

    /// Linux's `PROT_BTI` (arm64 `mman.h`): pages whose indirect branch
    /// targets must be BTI landing pads.
    #[cfg(all(
        target_arch = "aarch64",
        any(target_os = "linux", target_os = "android")
    ))]
    const PROT_BTI: libc::c_int = 0x10;

    impl Region {
        pub(crate) fn with_code(code: &[u8]) -> Result<Region, MemError> {
            let len = round_up(code.len(), page_size()).ok_or(MemError::BadSize)?;
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            let (prot, flags) = (
                // Apple silicon refuses to make anonymous pages executable
                // later: a MAP_JIT mapping is created with every right and
                // the per-thread write-protect switch is the W^X gate.
                libc::PROT_READ | libc::PROT_WRITE | libc::PROT_EXEC,
                libc::MAP_PRIVATE | libc::MAP_ANON | libc::MAP_JIT,
            );
            #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
            let (prot, flags) = (
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANON,
            );
            // SAFETY: an anonymous private mapping at an address the kernel
            // picks; it aliases nothing.
            let pointer = unsafe { libc::mmap(std::ptr::null_mut(), len, prot, flags, -1, 0) };
            if pointer == libc::MAP_FAILED {
                return Err(MemError::Os {
                    call: "mmap",
                    code: errno(),
                });
            }
            let region = Region {
                base: pointer.cast::<u8>(),
                len,
            };
            write(region.base, code);
            region.make_executable()?;
            Ok(region)
        }

        #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
        fn make_executable(&self) -> Result<(), MemError> {
            let pointer = self.base.cast::<libc::c_void>();
            #[cfg(all(
                target_arch = "aarch64",
                any(target_os = "linux", target_os = "android")
            ))]
            {
                // Ask for BTI enforcement first; kernels or processors
                // without it reject the flag, and the plain mapping
                // follows.
                let prot = libc::PROT_READ | libc::PROT_EXEC | PROT_BTI;
                // SAFETY: `pointer..+len` is our own mapping; nothing
                // refers to it as writable memory any more.
                if unsafe { libc::mprotect(pointer, self.len, prot) } == 0 {
                    flush(self.base, self.len);
                    return Ok(());
                }
            }
            // SAFETY: as above; the pages become read-execute, never
            // writable again.
            let result =
                unsafe { libc::mprotect(pointer, self.len, libc::PROT_READ | libc::PROT_EXEC) };
            if result != 0 {
                return Err(MemError::Os {
                    call: "mprotect",
                    code: errno(),
                });
            }
            flush(self.base, self.len);
            Ok(())
        }

        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        fn make_executable(&self) -> Result<(), MemError> {
            // `write` turned this thread's JIT write protection back on;
            // the instruction cache must still learn about the new code.
            flush(self.base, self.len);
            Ok(())
        }
    }

    impl Drop for Region {
        fn drop(&mut self) {
            // SAFETY: the mapping is ours and no code in it is running
            // (calls borrow the `ExecutableCode` that owns this region).
            unsafe { libc::munmap(self.base.cast::<libc::c_void>(), self.len) };
        }
    }

    #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
    fn write(pointer: *mut u8, code: &[u8]) {
        // SAFETY: `pointer` is a fresh read-write mapping at least
        // `code.len()` bytes long that nothing else references.
        unsafe { std::ptr::copy_nonoverlapping(code.as_ptr(), pointer, code.len()) };
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    fn write(pointer: *mut u8, code: &[u8]) {
        // SAFETY: switches this thread's view of MAP_JIT pages to
        // writable (and not executable); no generated code runs on this
        // thread until the switch below.
        unsafe { libc::pthread_jit_write_protect_np(0) };
        // SAFETY: `pointer` is a fresh MAP_JIT mapping at least
        // `code.len()` bytes long that nothing else references.
        unsafe { std::ptr::copy_nonoverlapping(code.as_ptr(), pointer, code.len()) };
        // SAFETY: back to executable and not writable for this thread.
        unsafe { libc::pthread_jit_write_protect_np(1) };
    }

    #[cfg(target_arch = "x86_64")]
    fn flush(_base: *mut u8, _len: usize) {
        // x86-64 keeps instruction fetch coherent with stores.
    }

    #[cfg(all(target_arch = "aarch64", target_os = "macos"))]
    fn flush(base: *mut u8, len: usize) {
        unsafe extern "C" {
            // libSystem: make instruction fetch see stores to the range.
            fn sys_icache_invalidate(start: *mut libc::c_void, len: libc::size_t);
        }
        // SAFETY: the range is our own mapping.
        unsafe { sys_icache_invalidate(base.cast::<libc::c_void>(), len) };
    }

    #[cfg(all(
        target_arch = "aarch64",
        any(target_os = "linux", target_os = "android")
    ))]
    fn flush(base: *mut u8, len: usize) {
        super::flush_arm64(base as usize, len);
    }
}

// ---- Windows --------------------------------------------------------------

#[cfg(all(any(target_arch = "x86_64", target_arch = "aarch64"), windows))]
#[allow(
    unsafe_code,
    reason = "ADR 0117: VirtualAlloc, VirtualProtect, FlushInstructionCache and VirtualFree"
)]
mod imp {
    use super::{Region, round_up};
    use crate::MemError;
    use windows_sys::Win32::Foundation::GetLastError;
    use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READ, PAGE_PROTECTION_FLAGS,
        PAGE_READWRITE, VirtualAlloc, VirtualFree, VirtualProtect,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    fn last_error() -> i32 {
        // SAFETY: reads this thread's last-error value.
        let code = unsafe { GetLastError() };
        code as i32
    }

    impl Region {
        pub(crate) fn with_code(code: &[u8]) -> Result<Region, MemError> {
            let len = round_up(code.len(), 4096).ok_or(MemError::BadSize)?;
            // SAFETY: a fresh committed read-write allocation at an address
            // the system picks; it aliases nothing.
            let pointer = unsafe {
                VirtualAlloc(
                    std::ptr::null(),
                    len,
                    MEM_COMMIT | MEM_RESERVE,
                    PAGE_READWRITE,
                )
            };
            if pointer.is_null() {
                return Err(MemError::Os {
                    call: "VirtualAlloc",
                    code: last_error(),
                });
            }
            let region = Region {
                base: pointer.cast::<u8>(),
                len,
            };
            // SAFETY: `pointer` is the fresh allocation, at least
            // `code.len()` bytes, that nothing else references.
            unsafe {
                std::ptr::copy_nonoverlapping(code.as_ptr(), pointer.cast::<u8>(), code.len())
            };
            let mut old: PAGE_PROTECTION_FLAGS = 0;
            // SAFETY: our own allocation becomes read-execute, never
            // writable again; `old` is a valid out pointer.
            let protected = unsafe { VirtualProtect(pointer, len, PAGE_EXECUTE_READ, &mut old) };
            if protected == 0 {
                return Err(MemError::Os {
                    call: "VirtualProtect",
                    code: last_error(),
                });
            }
            // SAFETY: the pseudo handle of this process.
            let process = unsafe { GetCurrentProcess() };
            // SAFETY: flushes the instruction cache for our own range.
            unsafe { FlushInstructionCache(process, pointer, len) };
            Ok(region)
        }
    }

    impl Drop for Region {
        fn drop(&mut self) {
            // SAFETY: the allocation is ours and no code in it is running.
            unsafe { VirtualFree(self.base.cast::<core::ffi::c_void>(), 0, MEM_RELEASE) };
        }
    }
}

// ---- Everything else: no executable memory ----------------------------------

#[cfg(not(any(
    all(
        any(target_arch = "x86_64", target_arch = "aarch64"),
        any(target_os = "linux", target_os = "android", target_os = "macos")
    ),
    all(any(target_arch = "x86_64", target_arch = "aarch64"), windows)
)))]
impl Region {
    pub(crate) fn with_code(_code: &[u8]) -> Result<Region, MemError> {
        let _ = round_up;
        Err(MemError::Unavailable(Unavailable::Platform(
            "no executable-memory adapter",
        )))
    }
}

/// Make instruction fetch see the stores to `base..base + len` (ARM64
/// Linux and Android: the architected cache-maintenance sequence, which
/// the kernel lets user space run).
#[cfg(all(
    target_arch = "aarch64",
    any(target_os = "linux", target_os = "android")
))]
#[allow(unsafe_code, reason = "ADR 0117: cache maintenance instructions")]
fn flush_arm64(base: usize, len: usize) {
    use std::arch::asm;
    let ctr: u64;
    // SAFETY: CTR_EL0 is readable from user space on Linux.
    unsafe { asm!("mrs {}, ctr_el0", out(reg) ctr, options(nomem, nostack, preserves_flags)) };
    let data_line = 4usize << ((ctr >> 16) & 0xF);
    let instruction_line = 4usize << (ctr & 0xF);
    let end = base + len;
    let mut address = base & !(data_line - 1);
    while address < end {
        // SAFETY: cleans a data cache line of our own mapping to the
        // point of unification; it changes no memory contents.
        unsafe { asm!("dc cvau, {}", in(reg) address, options(nostack, preserves_flags)) };
        address += data_line;
    }
    // SAFETY: a barrier.
    unsafe { asm!("dsb ish", options(nostack, preserves_flags)) };
    let mut address = base & !(instruction_line - 1);
    while address < end {
        // SAFETY: invalidates an instruction cache line of our mapping.
        unsafe { asm!("ic ivau, {}", in(reg) address, options(nostack, preserves_flags)) };
        address += instruction_line;
    }
    // SAFETY: barriers.
    unsafe { asm!("dsb ish", "isb", options(nostack, preserves_flags)) };
}
