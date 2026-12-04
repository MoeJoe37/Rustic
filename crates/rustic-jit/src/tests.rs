//! Differential tests: generated code against a reference interpreter of
//! [`Insn`] with the same mixed-mode driver the engine uses (enter at an
//! entry pc, run until the code returns a pc, interpret from there until
//! the next entry). They run on whatever the host is: natively on x86-64
//! and on AArch64 (CI runners, or QEMU user mode).

use crate::value::{self, FALSE, NULL, TRUE, UNDEFINED};
use crate::{
    Arg, BinOp, Compiled, FIRST_ENGINE_HOOK, Function, HOOK_FAILED, Hook, Insn, LOOP_BUDGET,
    Operand, UnOp,
};

/// ToNumber for the primitives the tests use.
fn to_number(bits: u64) -> f64 {
    match bits {
        TRUE => 1.0,
        FALSE | NULL => 0.0,
        UNDEFINED => f64::NAN,
        b => value::as_number(b).unwrap_or(f64::NAN),
    }
}

fn to_int32(n: f64) -> i32 {
    if !n.is_finite() {
        return 0;
    }
    let m = n.trunc().rem_euclid(4_294_967_296.0);
    (m as u64 as u32) as i32
}

fn truthy(bits: u64) -> bool {
    match bits {
        TRUE => true,
        FALSE | NULL | UNDEFINED => false,
        b => value::as_number(b).is_some_and(|n| n != 0.0 && !n.is_nan()),
    }
}

/// `==` and `===` on the test primitives.
fn equals(a: u64, b: u64, strict: bool) -> bool {
    match (value::as_number(a), value::as_number(b)) {
        (Some(x), Some(y)) => x == y,
        _ if a == b => true,
        _ if strict => false,
        _ => {
            let nullish = |v| v == NULL || v == UNDEFINED;
            if nullish(a) || nullish(b) {
                return nullish(a) && nullish(b);
            }
            to_number(a) == to_number(b)
        }
    }
}

pub(crate) fn ref_binary(op: BinOp, a: u64, b: u64) -> u64 {
    let (x, y) = (to_number(a), to_number(b));
    let num = value::number;
    match op {
        BinOp::Add => num(x + y),
        BinOp::Sub => num(x - y),
        BinOp::Mul => num(x * y),
        BinOp::Div => num(x / y),
        BinOp::Rem => num(x % y),
        BinOp::Exp => num(if y.is_nan() || (x.abs() == 1.0 && y.is_infinite()) {
            f64::NAN
        } else {
            x.powf(y)
        }),
        BinOp::Shl => num(f64::from(to_int32(x).wrapping_shl(to_int32(y) as u32 & 31))),
        BinOp::Sar => num(f64::from(to_int32(x) >> (to_int32(y) as u32 & 31))),
        BinOp::Shr => num(f64::from((to_int32(x) as u32) >> (to_int32(y) as u32 & 31))),
        BinOp::BitAnd => num(f64::from(to_int32(x) & to_int32(y))),
        BinOp::BitOr => num(f64::from(to_int32(x) | to_int32(y))),
        BinOp::BitXor => num(f64::from(to_int32(x) ^ to_int32(y))),
        BinOp::Eq => value::boolean(equals(a, b, false)),
        BinOp::NotEq => value::boolean(!equals(a, b, false)),
        BinOp::StrictEq => value::boolean(equals(a, b, true)),
        BinOp::StrictNotEq => value::boolean(!equals(a, b, true)),
        BinOp::Lt => value::boolean(x < y),
        BinOp::LtEq => value::boolean(x <= y),
        BinOp::Gt => value::boolean(x > y),
        BinOp::GtEq => value::boolean(x >= y),
    }
}

pub(crate) fn ref_unary(op: UnOp, a: u64) -> u64 {
    let x = to_number(a);
    match op {
        UnOp::Neg => value::number(-x),
        UnOp::Plus | UnOp::ToNumeric => value::number(x),
        UnOp::Not => value::boolean(!truthy(a)),
        UnOp::BitNot => value::number(f64::from(!to_int32(x))),
        UnOp::Inc => value::number(x + 1.0),
        UnOp::Dec => value::number(x - 1.0),
    }
}

/// The test engine: hook 3 counts and returns the count, hook 4 throws
/// when its operand is the Number 13.
#[derive(Debug, Default)]
pub(crate) struct Ctx {
    pub(crate) count: u64,
    pub(crate) threw: bool,
    pub(crate) hook_calls: u64,
}

pub(crate) const HOOK_COUNT: u16 = FIRST_ENGINE_HOOK;
pub(crate) const HOOK_THROW13: u16 = FIRST_ENGINE_HOOK + 1;

fn h_binary(ctx: &mut Ctx, op: u64, a: u64, b: u64) -> u64 {
    ctx.hook_calls += 1;
    ref_binary(BinOp::from_code(op).expect("operator"), a, b)
}
fn h_unary(ctx: &mut Ctx, op: u64, a: u64, _: u64) -> u64 {
    ctx.hook_calls += 1;
    ref_unary(UnOp::from_code(op).expect("operator"), a)
}
fn h_truthy(ctx: &mut Ctx, a: u64, _: u64, _: u64) -> u64 {
    ctx.hook_calls += 1;
    value::boolean(truthy(a))
}
fn h_count(ctx: &mut Ctx, _: u64, _: u64, _: u64) -> u64 {
    ctx.count += 1;
    value::number(ctx.count as f64)
}
fn h_throw13(ctx: &mut Ctx, a: u64, _: u64, _: u64) -> u64 {
    if value::as_number(a) == Some(13.0) {
        ctx.threw = true;
        return HOOK_FAILED;
    }
    a
}

pub(crate) const HOOKS: [Hook<Ctx>; 5] = [h_binary, h_unary, h_truthy, h_count, h_throw13];

/// How a run ended.
#[derive(Debug, PartialEq)]
pub(crate) enum Outcome {
    Return(u64),
    Throw(u32),
}

/// Interpret op `pc`; returns the next pc, or the outcome.
fn step(f: &Function, frame: &mut [u64], ctx: &mut Ctx, pc: usize) -> Result<usize, Outcome> {
    let reg = |frame: &[u64], r: u16| frame[usize::from(r)];
    let operand = |frame: &[u64], b: Operand| match b {
        Operand::Reg(r) => frame[usize::from(r)],
        Operand::Int(v) => value::number(f64::from(v)),
    };
    let next = pc + 1;
    match f.insns[pc] {
        Insn::Int { dst, value } => frame[usize::from(dst)] = value::number(f64::from(value)),
        Insn::Const { dst, bits } => frame[usize::from(dst)] = bits,
        Insn::Undefined { dst } => frame[usize::from(dst)] = UNDEFINED,
        Insn::Move { dst, src } => frame[usize::from(dst)] = reg(frame, src),
        Insn::Unary { op, dst, src } => frame[usize::from(dst)] = ref_unary(op, reg(frame, src)),
        Insn::Binary { op, dst, a, b } => {
            frame[usize::from(dst)] = ref_binary(op, reg(frame, a), operand(frame, b));
        }
        Insn::Jump { target } | Insn::Loop { target } => return Ok(target as usize),
        Insn::JumpIfTrue { cond, target } => {
            if truthy(reg(frame, cond)) {
                return Ok(target as usize);
            }
        }
        Insn::JumpIfFalse { cond, target } => {
            if !truthy(reg(frame, cond)) {
                return Ok(target as usize);
            }
        }
        Insn::JumpUnless { op, a, b, target } => {
            if ref_binary(op, reg(frame, a), operand(frame, b)) != TRUE {
                return Ok(target as usize);
            }
        }
        Insn::JumpIfNullish { src, target } => {
            let v = reg(frame, src);
            if v == NULL || v == UNDEFINED {
                return Ok(target as usize);
            }
        }
        Insn::JumpIfNotUndefined { src, target } => {
            if reg(frame, src) != UNDEFINED {
                return Ok(target as usize);
            }
        }
        Insn::JumpIfInt { a, value, target } => {
            if value::as_number(reg(frame, a)) == Some(f64::from(value)) {
                return Ok(target as usize);
            }
        }
        Insn::JumpIfStrictEq { a, b, target } => {
            if equals(reg(frame, a), reg(frame, b), true) {
                return Ok(target as usize);
            }
        }
        Insn::CheckTdz { src } => {
            if reg(frame, src) == value::UNINITIALIZED {
                return Err(Outcome::Throw(pc as u32));
            }
        }
        Insn::Hook { index, dst, args } => {
            let a = args.map(|a| match a {
                Arg::Reg(r) => reg(frame, r),
                Arg::Imm(v) => v,
            });
            let result = HOOKS[usize::from(index)](ctx, a[0], a[1], a[2]);
            if result == HOOK_FAILED {
                return Err(Outcome::Throw(pc as u32));
            }
            if let Some(dst) = dst {
                frame[usize::from(dst)] = result;
            }
        }
        Insn::Call { .. } | Insn::Exit => {}
        Insn::Return { src } => return Err(Outcome::Return(reg(frame, src))),
    }
    Ok(next)
}

/// Interpret the whole function.
pub(crate) fn interpret(f: &Function, frame: &mut [u64], ctx: &mut Ctx) -> Outcome {
    let mut pc = 0;
    loop {
        match step(f, frame, ctx, pc) {
            Ok(next) => pc = next,
            Err(outcome) => return outcome,
        }
    }
}

/// Run with compiled code, interpreting between entries.
pub(crate) fn run_mixed(
    f: &Function,
    code: &Compiled,
    frame: &mut [u64],
    ctx: &mut Ctx,
) -> (Outcome, u64) {
    let mut scratch = vec![0u64; code.scratch_slots().max(1)];
    let (outcome, entries, _) = run_mixed_with(f, code, frame, ctx, &mut scratch);
    (outcome, entries)
}

/// [`run_mixed`] on a given scratch buffer (the baseline code's type
/// feedback survives in it); also counts optimized-code deoptimizations.
pub(crate) fn run_mixed_with(
    f: &Function,
    code: &Compiled,
    frame: &mut [u64],
    ctx: &mut Ctx,
    scratch: &mut [u64],
) -> (Outcome, u64, u64) {
    let optimized = code.tier() == crate::Tier::Optimizing;
    let mut pc = 0usize;
    let mut entries = 0;
    let mut deopts = 0;
    loop {
        if let Some(entry) = code.entry_for(pc as u32) {
            entries += 1;
            ctx.threw = false;
            scratch[crate::SCRATCH_BUDGET] = LOOP_BUDGET;
            if optimized {
                scratch[crate::opt::SCRATCH_DEOPT] = crate::opt::NO_DEOPT;
            }
            let exit = code
                .run(entry, frame, scratch, ctx, &HOOKS)
                .expect("layout") as usize;
            if optimized && scratch[crate::opt::SCRATCH_DEOPT] != crate::opt::NO_DEOPT {
                assert_eq!(scratch[crate::opt::SCRATCH_DEOPT], exit as u64);
                deopts += 1;
            }
            if ctx.threw {
                return (Outcome::Throw(exit as u32 - 1), entries, deopts);
            }
            pc = exit;
        }
        // Interpret at least the op the code left at.
        match step(f, frame, ctx, pc) {
            Ok(next) => pc = next,
            Err(outcome) => return (outcome, entries, deopts),
        }
    }
}

/// Bits equal, or both NaN (the reference may produce a non-canonical
/// NaN only through `value::number`, which canonicalizes).
fn same(a: &Outcome, b: &Outcome) -> bool {
    a == b
}

/// A loop summing `i * i` and friends: `r0` result, `r1` counter.
fn sum_loop(n: i32) -> Function {
    use Insn::*;
    Function {
        insns: vec![
            Int { dst: 0, value: 0 },
            Int { dst: 1, value: 0 },
            // 2: header
            JumpUnless {
                op: BinOp::Lt,
                a: 1,
                b: Operand::Int(n),
                target: 9,
            },
            Binary {
                op: BinOp::Mul,
                dst: 2,
                a: 1,
                b: Operand::Reg(1),
            },
            Binary {
                op: BinOp::Add,
                dst: 0,
                a: 0,
                b: Operand::Reg(2),
            },
            Binary {
                op: BinOp::BitAnd,
                dst: 3,
                a: 0,
                b: Operand::Int(0xFFFF),
            },
            Binary {
                op: BinOp::Rem,
                dst: 4,
                a: 1,
                b: Operand::Int(7),
            },
            Unary {
                op: UnOp::Inc,
                dst: 1,
                src: 1,
            },
            Loop { target: 2 },
            // 9
            Binary {
                op: BinOp::Add,
                dst: 0,
                a: 0,
                b: Operand::Reg(3),
            },
            Return { src: 0 },
        ],
        registers: 5,
        params: 0,
        extra_entries: vec![],
    }
}

pub(crate) fn host_has_jit() -> bool {
    crate::availability().is_ok()
}

#[test]
fn baseline_runs_a_loop() {
    if !host_has_jit() {
        return;
    }
    let f = sum_loop(5000);
    let code = crate::baseline::compile(&f).expect("compiles");
    let mut frame = vec![UNDEFINED; 5];
    let mut ctx = Ctx::default();
    let (outcome, entries) = run_mixed(&f, &code, &mut frame, &mut ctx);
    let mut frame2 = vec![UNDEFINED; 5];
    let expected = interpret(&f, &mut frame2, &mut Ctx::default());
    assert_eq!(outcome, expected);
    assert_eq!(frame, frame2);
    // 5000 iterations with a safe point every LOOP_BUDGET.
    assert!((5..=10).contains(&entries), "{entries}");
    // Everything ran on the Number fast paths.
    assert_eq!(ctx.hook_calls, 0);
}

#[test]
fn baseline_slow_paths_and_hooks() {
    if !host_has_jit() {
        return;
    }
    use Insn::*;
    let f = Function {
        insns: vec![
            Const { dst: 0, bits: TRUE },
            Undefined { dst: 1 },
            Binary {
                op: BinOp::Add,
                dst: 2,
                a: 0,
                b: Operand::Int(1),
            }, // true + 1 = 2 (hook)
            Binary {
                op: BinOp::Lt,
                dst: 3,
                a: 1,
                b: Operand::Reg(2),
            }, // undefined < 2 = false (hook)
            Unary {
                op: UnOp::Not,
                dst: 4,
                src: 3,
            },
            Hook {
                index: HOOK_COUNT,
                dst: Some(5),
                args: [Arg::Imm(0); 3],
            },
            Hook {
                index: HOOK_COUNT,
                dst: Some(5),
                args: [Arg::Imm(0); 3],
            },
            Binary {
                op: BinOp::Exp,
                dst: 6,
                a: 5,
                b: Operand::Int(10),
            },
            Unary {
                op: UnOp::Neg,
                dst: 7,
                src: 1,
            }, // -undefined = NaN
            Binary {
                op: BinOp::Shr,
                dst: 8,
                a: 7,
                b: Operand::Int(0),
            },
            Call {
                callee: 0,
                dst: 9,
                args: 0,
                argc: 0,
            },
            Binary {
                op: BinOp::StrictEq,
                dst: 9,
                a: 1,
                b: Operand::Reg(1),
            },
            JumpIfFalse {
                cond: 9,
                target: 14,
            },
            Int { dst: 9, value: 77 },
            Return { src: 6 },
        ],
        registers: 10,
        params: 0,
        extra_entries: vec![],
    };
    let code = crate::baseline::compile(&f).expect("compiles");
    let mut frame = vec![UNDEFINED; 10];
    let mut ctx = Ctx::default();
    let (outcome, _) = run_mixed(&f, &code, &mut frame, &mut ctx);
    let mut frame2 = vec![UNDEFINED; 10];
    let expected = interpret(&f, &mut frame2, &mut Ctx::default());
    assert_eq!(outcome, expected);
    assert_eq!(outcome, Outcome::Return(value::number(1024.0)));
    assert_eq!(frame, frame2);
    // The Call recorded its callee.
    assert!(ctx.hook_calls > 0);
}

#[test]
fn baseline_hook_throw_reports_the_op() {
    if !host_has_jit() {
        return;
    }
    use Insn::*;
    let f = Function {
        insns: vec![
            Int { dst: 0, value: 12 },
            Unary {
                op: UnOp::Inc,
                dst: 0,
                src: 0,
            },
            Hook {
                index: HOOK_THROW13,
                dst: Some(1),
                args: [Arg::Reg(0), Arg::Imm(0), Arg::Imm(0)],
            },
            Return { src: 1 },
        ],
        registers: 2,
        params: 0,
        extra_entries: vec![],
    };
    let code = crate::baseline::compile(&f).expect("compiles");
    let mut frame = vec![UNDEFINED; 2];
    let (outcome, _) = run_mixed(&f, &code, &mut frame, &mut Ctx::default());
    assert_eq!(outcome, Outcome::Throw(2));
    // The registers written before the throw are in the frame.
    assert_eq!(frame[0], value::number(13.0));
}

/// A small deterministic generator (xorshift).
pub(crate) struct Rng(pub(crate) u64);

impl Rng {
    pub(crate) fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    pub(crate) fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

const INTERESTING: [f64; 16] = [
    0.0,
    -0.0,
    1.0,
    -1.0,
    0.5,
    2.0,
    3.0,
    7.0,
    -7.5,
    1e10,
    -2147483648.0,
    2147483647.0,
    4294967296.0,
    f64::INFINITY,
    f64::NAN,
    1e300,
];

pub(crate) fn random_value(rng: &mut Rng) -> u64 {
    match rng.below(10) {
        0 => [TRUE, FALSE, NULL, UNDEFINED][rng.below(4) as usize],
        1..=4 => value::number(INTERESTING[rng.below(16) as usize]),
        _ => value::number(rng.below(200) as f64 - 100.0),
    }
}

/// A random program: straight-line ops over `r0..r6`, inside a counted
/// loop on `r7`, with forward conditional skips.
pub(crate) fn random_function(rng: &mut Rng) -> Function {
    use Insn::*;
    let mut insns = Vec::new();
    for r in 0..7 {
        let bits = random_value(rng);
        insns.push(Const { dst: r, bits });
    }
    insns.push(Int { dst: 7, value: 0 });
    let header = insns.len() as u32;
    // Patched below.
    insns.push(Exit);
    let body = 3 + rng.below(12);
    let ops = [
        BinOp::Add,
        BinOp::Sub,
        BinOp::Mul,
        BinOp::Div,
        BinOp::Rem,
        BinOp::Shl,
        BinOp::Sar,
        BinOp::Shr,
        BinOp::BitAnd,
        BinOp::BitOr,
        BinOp::BitXor,
        BinOp::Lt,
        BinOp::GtEq,
        BinOp::StrictEq,
        BinOp::Eq,
        BinOp::NotEq,
        BinOp::Exp,
    ];
    let mut skips = Vec::new();
    for _ in 0..body {
        let r = |rng: &mut Rng| rng.below(7) as u16;
        let b = |rng: &mut Rng| {
            if rng.below(3) == 0 {
                Operand::Int(rng.below(40) as i32 - 20)
            } else {
                Operand::Reg(rng.below(7) as u16)
            }
        };
        let insn = match rng.below(10) {
            0..=4 => Binary {
                op: ops[rng.below(ops.len() as u64) as usize],
                dst: r(rng),
                a: r(rng),
                b: b(rng),
            },
            5 => Unary {
                op: UnOp::ALL[rng.below(7) as usize],
                dst: r(rng),
                src: r(rng),
            },
            6 => Move {
                dst: r(rng),
                src: r(rng),
            },
            7 => {
                skips.push(insns.len());
                JumpUnless {
                    op: [BinOp::Lt, BinOp::Gt, BinOp::StrictEq, BinOp::LtEq][rng.below(4) as usize],
                    a: r(rng),
                    b: b(rng),
                    target: 0,
                }
            }
            8 => {
                skips.push(insns.len());
                if rng.below(2) == 0 {
                    JumpIfTrue {
                        cond: r(rng),
                        target: 0,
                    }
                } else {
                    JumpIfFalse {
                        cond: r(rng),
                        target: 0,
                    }
                }
            }
            _ => Const {
                dst: r(rng),
                bits: random_value(rng),
            },
        };
        insns.push(insn);
    }
    let latch = insns.len() as u32;
    // Forward skips land somewhere after themselves, at most the latch.
    for at in skips {
        let span = u64::from(latch) - at as u64;
        let target = at as u32 + 1 + rng.below(span) as u32;
        match &mut insns[at] {
            JumpUnless { target: t, .. }
            | JumpIfTrue { target: t, .. }
            | JumpIfFalse { target: t, .. } => *t = target,
            _ => unreachable!(),
        }
    }
    insns.push(Unary {
        op: UnOp::Inc,
        dst: 7,
        src: 7,
    });
    insns.push(Loop { target: header });
    let end = insns.len() as u32;
    let iterations = rng.below(3000) as i32;
    insns[header as usize] = JumpUnless {
        op: BinOp::Lt,
        a: 7,
        b: Operand::Int(iterations),
        target: end,
    };
    let result = rng.below(7) as u16;
    insns.push(Return { src: result });
    Function {
        insns,
        registers: 8,
        params: 0,
        extra_entries: vec![],
    }
}

#[test]
fn baseline_matches_the_reference_on_random_programs() {
    if !host_has_jit() {
        return;
    }
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    for case in 0..300 {
        let f = random_function(&mut rng);
        let code = crate::baseline::compile(&f).expect("compiles");
        let mut frame = vec![UNDEFINED; 8];
        let (outcome, _) = run_mixed(&f, &code, &mut frame, &mut Ctx::default());
        let mut frame2 = vec![UNDEFINED; 8];
        let expected = interpret(&f, &mut frame2, &mut Ctx::default());
        assert!(same(&outcome, &expected), "case {case}: {f:?}");
        assert_eq!(frame, frame2, "case {case}: {f:?}");
    }
}

#[test]
fn arm64_baseline_code_generates() {
    // ARM64 code for the same programs assembles on any host, with a
    // `bti c` prologue and a `bti j` at each entry.
    let mut rng = Rng(42);
    for _ in 0..50 {
        let f = random_function(&mut rng);
        let (bytes, entries) = crate::generate(crate::Arch::Arm64, crate::Abi::Aapcs64, |m| {
            crate::baseline::emit(m, &f)
        })
        .expect("assembles");
        assert_eq!(&bytes[..4], &0xD503_245Fu32.to_le_bytes());
        for (_, offset) in entries {
            let at = offset as usize;
            assert_eq!(&bytes[at..at + 4], &0xD503_249Fu32.to_le_bytes());
        }
    }
}

/// Run `f` on baseline code and return its scratch buffer: the type
/// feedback the optimizing tier speculates on.
fn train(f: &Function, frame: &[u64]) -> Vec<u64> {
    let code = crate::baseline::compile(f).expect("baseline compiles");
    let mut scratch = vec![0u64; code.scratch_slots()];
    let mut frame = frame.to_vec();
    run_mixed_with(f, &code, &mut frame, &mut Ctx::default(), &mut scratch);
    scratch
}

/// Optimized code for `f` built from `feedback`, run from `frame`,
/// against the reference interpreter; returns (hook calls, deopts).
fn check_optimized(f: &Function, feedback: &[u64], frame: &[u64], what: &str) -> (u64, u64) {
    let code = crate::opt::compile(f, feedback).expect("optimizing tier compiles");
    assert_eq!(code.tier(), crate::Tier::Optimizing);
    let mut scratch = vec![0u64; code.scratch_slots()];
    let mut ours = frame.to_vec();
    let mut ctx = Ctx::default();
    let (outcome, _, deopts) = run_mixed_with(f, &code, &mut ours, &mut ctx, &mut scratch);
    let mut reference = frame.to_vec();
    let expected = interpret(f, &mut reference, &mut Ctx::default());
    assert!(
        same(&outcome, &expected),
        "{what}: {outcome:?} vs {expected:?}: {f:?}"
    );
    assert_eq!(ours, reference, "{what}: {f:?}");
    (ctx.hook_calls, deopts)
}

#[test]
fn optimized_code_hoists_loop_guards() {
    let f = sum_loop(5000);
    let mut feedback = vec![0u64; crate::baseline::scratch_slots(&f)];
    for pc in [2usize, 3, 4, 5, 6, 7] {
        feedback[crate::baseline::feedback_slot(pc)] = crate::FEEDBACK_NUMBER;
    }
    let analysis = crate::opt::analyze(&f, &feedback).expect("analyzes");
    let at_header = analysis.types_at(2);
    // The counter and the sum are Numbers on entry to the loop header, so
    // the body checks neither.
    assert_eq!(at_header[0], crate::opt::Ty::Number);
    assert_eq!(at_header[1], crate::opt::Ty::Number);
    assert!(analysis.is_leader(2));
    if !host_has_jit() {
        return;
    }
    let (hooks, deopts) = check_optimized(&f, &feedback, &[UNDEFINED; 5], "sum loop");
    assert_eq!(hooks, 0);
    assert_eq!(deopts, 0);
}

#[test]
fn optimized_code_uses_real_baseline_feedback() {
    if !host_has_jit() {
        return;
    }
    let f = sum_loop(3000);
    let feedback = train(&f, &[UNDEFINED; 5]);
    assert_eq!(
        feedback[crate::baseline::feedback_slot(4)],
        crate::FEEDBACK_NUMBER
    );
    let (hooks, deopts) = check_optimized(&f, &feedback, &[UNDEFINED; 5], "trained");
    assert_eq!((hooks, deopts), (0, 0));
}

/// `r0` is a parameter: the loop adds it to `r1` 100 times.
fn add_param_loop() -> Function {
    use Insn::*;
    Function {
        insns: vec![
            Int { dst: 1, value: 0 },
            Int { dst: 2, value: 0 },
            // 2: header
            JumpUnless {
                op: BinOp::Lt,
                a: 2,
                b: Operand::Int(100),
                target: 6,
            },
            Binary {
                op: BinOp::Add,
                dst: 1,
                a: 1,
                b: Operand::Reg(0),
            },
            Unary {
                op: UnOp::Inc,
                dst: 2,
                src: 2,
            },
            Loop { target: 2 },
            // 6
            Return { src: 1 },
        ],
        registers: 3,
        params: 1,
        extra_entries: vec![],
    }
}

#[test]
fn a_failed_speculation_deoptimizes_to_the_interpreter() {
    if !host_has_jit() {
        return;
    }
    let f = add_param_loop();
    let number = [value::number(2.5), UNDEFINED, UNDEFINED];
    let feedback = train(&f, &number);
    assert_eq!(
        feedback[crate::baseline::feedback_slot(3)],
        crate::FEEDBACK_NUMBER
    );
    // The trained types: no deoptimization.
    assert_eq!(check_optimized(&f, &feedback, &number, "numbers").1, 0);
    // A Boolean parameter breaks the speculation on `r1 + r0`: the code
    // leaves before the op and the interpreter produces the result.
    let (_, deopts) = check_optimized(&f, &feedback, &[TRUE, UNDEFINED, UNDEFINED], "boolean");
    assert!(deopts > 0);
    let (_, deopts) = check_optimized(&f, &feedback, &[NULL, UNDEFINED, UNDEFINED], "null");
    assert!(deopts > 0);
}

#[test]
fn optimized_code_matches_the_reference_on_random_programs() {
    if !host_has_jit() {
        return;
    }
    let mut rng = Rng(0x0123_4567_89AB_CDEF);
    for case in 0..300 {
        let f = random_function(&mut rng);
        let frame = vec![UNDEFINED; 8];
        // Real feedback, then feedback that lies (every op "saw only
        // Numbers"): speculation must fail safely wherever it is wrong.
        let real = train(&f, &frame);
        check_optimized(&f, &real, &frame, &format!("case {case} trained"));
        let lying: Vec<u64> = (0..crate::baseline::scratch_slots(&f))
            .map(|_| {
                if rng.below(4) == 0 {
                    0
                } else {
                    crate::FEEDBACK_NUMBER
                }
            })
            .collect();
        check_optimized(&f, &lying, &frame, &format!("case {case} lying"));
    }
}

#[test]
fn optimized_code_generates_for_both_architectures() {
    let mut rng = Rng(7);
    for _ in 0..50 {
        let f = random_function(&mut rng);
        let feedback = vec![crate::FEEDBACK_NUMBER; crate::baseline::scratch_slots(&f)];
        let analysis = crate::opt::analyze(&f, &feedback).expect("analyzes");
        let (bytes, entries) = crate::generate(crate::Arch::Arm64, crate::Abi::Aapcs64, |m| {
            crate::opt::emit(m, &f, &analysis)
        })
        .expect("assembles for AArch64");
        assert_eq!(&bytes[..4], &0xD503_245Fu32.to_le_bytes());
        assert_eq!(entries.len(), crate::baseline::entry_pcs(&f).len());
        for (_, offset) in entries {
            let at = offset as usize;
            assert_eq!(&bytes[at..at + 4], &0xD503_249Fu32.to_le_bytes());
        }
        for abi in [crate::Abi::SysV64, crate::Abi::Win64] {
            crate::generate(crate::Arch::X64, abi, |m| {
                crate::opt::emit(m, &f, &analysis)
            })
            .expect("assembles for x86-64");
        }
    }
}
