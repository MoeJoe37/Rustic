//! Rustic's own machine-code encoders (PERF-03): an x86-64 assembler and
//! an AArch64 assembler over a shared label and fixup buffer. Each emits
//! exactly the instruction forms the code generators use; the unit tests
//! compare every form with encodings produced by `llvm-mc`.

pub mod arm64;
pub mod x64;

/// A position in the code that branches can target before it is bound.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Label(u32);

/// How a branch's displacement is stored.
#[derive(Clone, Copy, Debug)]
enum FixupKind {
    /// x86-64: a 32-bit displacement from the end of the field.
    Rel32,
    /// AArch64 `B`/`BL`: a 26-bit word displacement in bits 0..26.
    Branch26,
    /// AArch64 `B.cond`/`CBZ`: a 19-bit word displacement in bits 5..24.
    Branch19,
}

#[derive(Clone, Copy, Debug)]
struct Fixup {
    at: u32,
    label: Label,
    kind: FixupKind,
}

/// Why assembling failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AsmError {
    /// A label was used but never bound.
    Unbound,
    /// A branch displacement does not fit its field.
    OutOfRange,
    /// The code outgrew the limit of the executable boundary.
    TooLarge,
}

/// Bytes plus labels.
#[derive(Debug, Default)]
pub struct Buffer {
    bytes: Vec<u8>,
    labels: Vec<Option<u32>>,
    fixups: Vec<Fixup>,
}

impl Buffer {
    /// The current offset.
    pub fn offset(&self) -> u32 {
        // The finished code is checked against `MAX_CODE_BYTES` (16 MiB).
        u32::try_from(self.bytes.len()).unwrap_or(u32::MAX)
    }

    /// A new unbound label.
    pub fn label(&mut self) -> Label {
        let label = Label(u32::try_from(self.labels.len()).unwrap_or(u32::MAX));
        self.labels.push(None);
        label
    }

    /// Bind `label` here.
    pub fn bind(&mut self, label: Label) {
        let offset = self.offset();
        self.labels[label.0 as usize] = Some(offset);
    }

    /// Where `label` is bound, if it is.
    pub fn bound(&self, label: Label) -> Option<u32> {
        self.labels.get(label.0 as usize).copied().flatten()
    }

    fn byte(&mut self, b: u8) {
        self.bytes.push(b);
    }

    fn bytes(&mut self, b: &[u8]) {
        self.bytes.extend_from_slice(b);
    }

    fn u32(&mut self, w: u32) {
        self.bytes.extend_from_slice(&w.to_le_bytes());
    }

    fn fixup(&mut self, label: Label, kind: FixupKind) {
        let at = self.offset();
        self.fixups.push(Fixup { at, label, kind });
    }

    /// Resolve every branch and return the code.
    pub fn finish(mut self) -> Result<Vec<u8>, AsmError> {
        if self.bytes.len() > rustic_jit_mem::MAX_CODE_BYTES {
            return Err(AsmError::TooLarge);
        }
        for fixup in std::mem::take(&mut self.fixups) {
            let target = self.labels[fixup.label.0 as usize].ok_or(AsmError::Unbound)?;
            let at = fixup.at as usize;
            match fixup.kind {
                FixupKind::Rel32 => {
                    let delta = i64::from(target) - (i64::from(fixup.at) + 4);
                    let delta = i32::try_from(delta).map_err(|_| AsmError::OutOfRange)?;
                    self.bytes[at..at + 4].copy_from_slice(&delta.to_le_bytes());
                }
                FixupKind::Branch26 | FixupKind::Branch19 => {
                    let delta = (i64::from(target) - i64::from(fixup.at)) / 4;
                    let mut word =
                        u32::from_le_bytes(self.bytes[at..at + 4].try_into().expect("4 bytes"));
                    let (bits, shift) = match fixup.kind {
                        FixupKind::Branch26 => (26, 0),
                        _ => (19, 5),
                    };
                    let limit = 1i64 << (bits - 1);
                    if !(-limit..limit).contains(&delta) {
                        return Err(AsmError::OutOfRange);
                    }
                    let mask = (1u32 << bits) - 1;
                    // The range check above makes the truncation exact.
                    word |= ((delta as u32) & mask) << shift;
                    self.bytes[at..at + 4].copy_from_slice(&word.to_le_bytes());
                }
            }
        }
        Ok(self.bytes)
    }

    /// The bytes so far (branches unresolved), for tests.
    pub fn raw(&self) -> &[u8] {
        &self.bytes
    }
}
