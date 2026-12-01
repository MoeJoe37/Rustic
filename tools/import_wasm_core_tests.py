#!/usr/bin/env python3
"""Import and pre-compile the official WebAssembly/spec core testsuite for Rustic.

Compiles `.wast` spec scripts from a pinned `WebAssembly/spec` checkout into a
compact, deterministic binary bundle (`spec_core_cases.bin`) alongside a
SHA-256 manifest (`spec_manifest.json`) and upstream Apache-2.0 license notice
(`WASM-SPEC-LICENSE.md`). Pure Python 3.11+ standard library; no external tools
or Rust crates required.

Usage:
    python3 tools/import_wasm_core_tests.py --vendor /tmp/wasm-spec
    python3 tools/import_wasm_core_tests.py --check
"""

from __future__ import annotations

import argparse
import hashlib
import json
import math
import struct
import subprocess
import sys
from dataclasses import dataclass, field
from decimal import Decimal
from fractions import Fraction
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parents[1]
DESTINATION = ROOT / "crates/rustic-wasm/tests/fixtures"
FIXTURE = DESTINATION / "spec_core_cases.bin"
MANIFEST = DESTINATION / "spec_manifest.json"
LICENSE_OUT = DESTINATION / "WASM-SPEC-LICENSE.md"

REPOSITORY = "https://github.com/WebAssembly/spec"
REVISION = "fad6ff682c3dddf4dc35d9df6997ce91ebe15435"
MAGIC = b"RWSM\x01\x00\x00\x00"

# Text-format-only tests (lexer/annotations/id/comments/obsolete syntax) that
# do not test the binary decoder, validator, or execution semantics.
TEXT_ONLY_FILES = {
    "annotations.wast": "WAT text-format custom annotation lexer tests",
    "comments.wast": "WAT text-format comment lexer tests",
    "id.wast": "WAT text-format identifier syntax tests",
    "obsolete-keywords.wast": "WAT text-format obsolete keyword lexer tests",
    "token.wast": "WAT text-format token separation lexer tests",
}

# ---------------------------------------------------------------------------
# LEB128 and binary helpers
# ---------------------------------------------------------------------------


def uleb(n: int) -> bytes:
    if n < 0:
        raise ValueError(f"negative uleb: {n}")
    out = bytearray()
    while True:
        b = n & 0x7F
        n >>= 7
        if n:
            out.append(b | 0x80)
        else:
            out.append(b)
            return bytes(out)


def sleb(n: int) -> bytes:
    out = bytearray()
    while True:
        b = n & 0x7F
        n >>= 7
        if (n == 0 and (b & 0x40) == 0) or (n == -1 and (b & 0x40) != 0):
            out.append(b)
            return bytes(out)
        out.append(b | 0x80)


def enc_str(data: bytes) -> bytes:
    return uleb(len(data)) + data


def enc_section(sec_id: int, payload: bytes) -> bytes:
    return bytes([sec_id]) + uleb(len(payload)) + payload


def enc_vec(items: list[bytes]) -> bytes:
    return uleb(len(items)) + b"".join(items)


# ---------------------------------------------------------------------------
# S-expression tokenizer and parser
# ---------------------------------------------------------------------------


@dataclass
class StrLit:
    raw: bytes


@dataclass
class Atom:
    text: str


SExpr = list[Any] | Atom | StrLit


class ParseError(Exception):
    pass


def parse_wast_string(src: str, i: int) -> tuple[bytes, int]:
    """Parse a WAT string literal starting at src[i] == '\"'."""
    i += 1
    out = bytearray()
    n = len(src)
    while i < n:
        ch = src[i]
        if ch == '"':
            return bytes(out), i + 1
        if ch == "\\":
            i += 1
            if i >= n:
                raise ParseError("unterminated string escape")
            esc = src[i]
            if esc == "t":
                out.append(0x09)
                i += 1
            elif esc == "n":
                out.append(0x0A)
                i += 1
            elif esc == "r":
                out.append(0x0D)
                i += 1
            elif esc == '"':
                out.append(0x22)
                i += 1
            elif esc == "'":
                out.append(0x27)
                i += 1
            elif esc == "\\":
                out.append(0x5C)
                i += 1
            elif esc == "u":
                i += 1
                if i >= n or src[i] != "{":
                    raise ParseError("expected '{' in \\u escape")
                end = src.find("}", i + 1)
                if end < 0:
                    raise ParseError("unterminated \\u{...}")
                code = int(src[i + 1 : end].replace("_", ""), 16)
                out.extend(chr(code).encode("utf-8"))
                i = end + 1
            else:
                if i + 1 >= n:
                    raise ParseError("short hex escape")
                out.append(int(src[i : i + 2], 16))
                i += 2
        else:
            out.extend(ch.encode("utf-8"))
            i += 1
    raise ParseError("unterminated string")


def parse_sexprs(src: str) -> list[Any]:
    """Parse a `.wast` source string into a list of S-expressions."""
    n = len(src)
    i = 0
    stack: list[list[Any]] = [[]]
    annot_depth = 0
    while i < n:
        ch = src[i]
        if ch in " \t\r\n":
            i += 1
            continue
        if ch == ";" and i + 1 < n and src[i + 1] == ";":
            nl = src.find("\n", i + 2)
            i = n if nl < 0 else nl + 1
            continue
        if ch == "(" and i + 1 < n and src[i + 1] == ";":
            depth = 1
            i += 2
            while i < n and depth > 0:
                if src[i] == "(" and i + 1 < n and src[i + 1] == ";":
                    depth += 1
                    i += 2
                elif src[i] == ";" and i + 1 < n and src[i + 1] == ")":
                    depth -= 1
                    i += 2
                else:
                    i += 1
            if depth != 0:
                raise ParseError("unterminated block comment")
            continue
        if ch == "(" and i + 1 < n and src[i + 1] == "@":
            # Skip WAT custom annotation `(@...)`
            annot_depth = 1
            i += 2
            while i < n and annot_depth > 0:
                c = src[i]
                if c == '"':
                    _, i = parse_wast_string(src, i)
                elif c == ";" and i + 1 < n and src[i + 1] == ";":
                    nl = src.find("\n", i + 2)
                    i = n if nl < 0 else nl + 1
                elif c == "(" and i + 1 < n and src[i + 1] == ";":
                    bd = 1
                    i += 2
                    while i < n and bd > 0:
                        if src[i] == "(" and i + 1 < n and src[i + 1] == ";":
                            bd += 1
                            i += 2
                        elif src[i] == ";" and i + 1 < n and src[i + 1] == ")":
                            bd -= 1
                            i += 2
                        else:
                            i += 1
                elif c == "(":
                    annot_depth += 1
                    i += 1
                elif c == ")":
                    annot_depth -= 1
                    i += 1
                else:
                    i += 1
            continue
        if ch == "(":
            lst: list[Any] = []
            stack[-1].append(lst)
            stack.append(lst)
            i += 1
            continue
        if ch == ")":
            if len(stack) == 1:
                raise ParseError("unexpected ')'")
            stack.pop()
            i += 1
            continue
        if ch == '"':
            raw, i = parse_wast_string(src, i)
            stack[-1].append(StrLit(raw))
            continue
        start = i
        while i < n and src[i] not in ' \t\r\n()"':
            if src[i] == ";" and i + 1 < n and src[i + 1] == ";":
                break
            i += 1
        stack[-1].append(Atom(src[start:i]))
    if len(stack) != 1:
        raise ParseError("unterminated '('")
    return stack[0]


# ---------------------------------------------------------------------------
# Numeric literal parsing (exact IEEE-754 f32/f64 rounding)
# ---------------------------------------------------------------------------


def parse_int(text: str, bits: int = 32, signed_ok: bool = True) -> int:
    s = text.replace("_", "")
    neg = False
    if s.startswith("+"):
        s = s[1:]
    elif s.startswith("-"):
        neg = True
        s = s[1:]
    base = 16 if s.lower().startswith("0x") else 10
    if base == 16:
        s = s[2:]
    val = int(s, base)
    if neg:
        val = -val
    if signed_ok:
        lo = -(1 << (bits - 1))
        hi = (1 << bits) - 1
        if val < lo or val > hi:
            raise ParseError(f"integer out of range for i{bits}: {text}")
        if val < 0:
            return val
        if val >= (1 << (bits - 1)):
            return val - (1 << bits)
        return val
    else:
        if val < 0 or val >= (1 << bits):
            raise ParseError(f"unsigned integer out of range for u{bits}: {text}")
        return val


def parse_u32(text: str) -> int:
    return parse_int(text, 32, signed_ok=False)


def parse_u64(text: str) -> int:
    return parse_int(text, 64, signed_ok=False)


def round_fraction_to_ieee(frac: Fraction, neg: bool, exp_bits: int, mant_bits: int) -> int:
    """Exact round-to-nearest-ties-to-even from positive/zero Fraction to IEEE-754 bits."""
    sign_bit = 1 << (exp_bits + mant_bits) if neg else 0
    if frac == 0:
        return sign_bit
    bias = (1 << (exp_bits - 1)) - 1
    max_exp = (1 << exp_bits) - 1
    min_normal_exp = 1 - bias
    min_subnormal_exp = min_normal_exp - mant_bits

    # Find floor(log2(frac))
    num = frac.numerator
    den = frac.denominator
    e = num.bit_length() - den.bit_length()
    # Adjust e so that 2^e <= num/den < 2^(e+1)
    if e >= 0:
        if num < (den << e):
            e -= 1
        elif num >= (den << (e + 1)):
            e += 1
    else:
        if (num << (-e)) < den:
            e -= 1
        elif (num << (-e - 1)) >= den:
            e += 1

    if e > bias:
        return sign_bit | (max_exp << mant_bits)

    if e >= min_normal_exp:
        shift = mant_bits - e
        if shift >= 0:
            scaled_num = num << shift
            scaled_den = den
        else:
            scaled_num = num
            scaled_den = den << (-shift)
        q, r = divmod(scaled_num, scaled_den)
        twice_r = r << 1
        if twice_r > scaled_den or (twice_r == scaled_den and (q & 1)):
            q += 1
        if q == (1 << (mant_bits + 1)):
            q >>= 1
            e += 1
            if e > bias:
                return sign_bit | (max_exp << mant_bits)
        biased = e + bias
        mant = q - (1 << mant_bits)
        return sign_bit | (biased << mant_bits) | mant
    else:
        # Subnormal or underflow
        shift = -min_subnormal_exp
        scaled_num = num << shift
        scaled_den = den
        q, r = divmod(scaled_num, scaled_den)
        twice_r = r << 1
        if twice_r > scaled_den or (twice_r == scaled_den and (q & 1)):
            q += 1
        if q == (1 << mant_bits):
            # Rounded up to smallest normal
            return sign_bit | (1 << mant_bits)
        return sign_bit | q


def parse_float_bits(text: str, bits: int) -> int:
    s = text.replace("_", "")
    neg = False
    if s.startswith("+"):
        s = s[1:]
    elif s.startswith("-"):
        neg = True
        s = s[1:]
    sl = s.lower()
    exp_bits = 8 if bits == 32 else 11
    mant_bits = 23 if bits == 32 else 52
    sign_bit = (1 << (bits - 1)) if neg else 0
    exp_mask = ((1 << exp_bits) - 1) << mant_bits
    quiet_bit = 1 << (mant_bits - 1)

    if sl == "inf":
        return sign_bit | exp_mask
    if sl == "nan":
        return sign_bit | exp_mask | quiet_bit
    if sl.startswith("nan:0x"):
        payload = int(sl[6:], 16)
        if payload == 0 or payload >= (1 << mant_bits):
            raise ParseError(f"nan payload out of range: {text}")
        return sign_bit | exp_mask | payload

    if sl.startswith("0x"):
        body = sl[2:]
        if "p" in body:
            mant_str, exp_str = body.split("p", 1)
            exp2 = int(exp_str, 10)
        else:
            mant_str, exp2 = body, 0
        if "." in mant_str:
            int_part, frac_part = mant_str.split(".", 1)
        else:
            int_part, frac_part = mant_str, ""
        digits = (int_part or "0") + frac_part
        frac_bits = len(frac_part) * 4
        val = int(digits, 16) if digits else 0
        if val == 0:
            return sign_bit
        total_exp = exp2 - frac_bits
        if total_exp >= 0:
            frac = Fraction(val << total_exp, 1)
        else:
            frac = Fraction(val, 1 << (-total_exp))
        return round_fraction_to_ieee(frac, neg, exp_bits, mant_bits)

    # Decimal float: exact via Decimal -> Fraction
    d = Decimal(sl)
    if d.is_zero():
        return sign_bit
    # Fast overflow/underflow guard before Fraction conversion
    adj = d.adjusted()
    if bits == 32 and adj > 45:
        return sign_bit | exp_mask
    if bits == 32 and adj < -50:
        return sign_bit
    if bits == 64 and adj > 320:
        return sign_bit | exp_mask
    if bits == 64 and adj < -340:
        return sign_bit
    frac = Fraction(d)
    return round_fraction_to_ieee(frac, neg, exp_bits, mant_bits)


# ---------------------------------------------------------------------------
# Opcode tables
# ---------------------------------------------------------------------------

SIMPLE_CORE_OPS: dict[str, int] = {
    "unreachable": 0x00,
    "nop": 0x01,
    "return": 0x0F,
    "drop": 0x1A,
    "i32.eqz": 0x45,
    "i32.eq": 0x46,
    "i32.ne": 0x47,
    "i32.lt_s": 0x48,
    "i32.lt_u": 0x49,
    "i32.gt_s": 0x4A,
    "i32.gt_u": 0x4B,
    "i32.le_s": 0x4C,
    "i32.le_u": 0x4D,
    "i32.ge_s": 0x4E,
    "i32.ge_u": 0x4F,
    "i64.eqz": 0x50,
    "i64.eq": 0x51,
    "i64.ne": 0x52,
    "i64.lt_s": 0x53,
    "i64.lt_u": 0x54,
    "i64.gt_s": 0x55,
    "i64.gt_u": 0x56,
    "i64.le_s": 0x57,
    "i64.le_u": 0x58,
    "i64.ge_s": 0x59,
    "i64.ge_u": 0x5A,
    "f32.eq": 0x5B,
    "f32.ne": 0x5C,
    "f32.lt": 0x5D,
    "f32.gt": 0x5E,
    "f32.le": 0x5F,
    "f32.ge": 0x60,
    "f64.eq": 0x61,
    "f64.ne": 0x62,
    "f64.lt": 0x63,
    "f64.gt": 0x64,
    "f64.le": 0x65,
    "f64.ge": 0x66,
    "i32.clz": 0x67,
    "i32.ctz": 0x68,
    "i32.popcnt": 0x69,
    "i32.add": 0x6A,
    "i32.sub": 0x6B,
    "i32.mul": 0x6C,
    "i32.div_s": 0x6D,
    "i32.div_u": 0x6E,
    "i32.rem_s": 0x6F,
    "i32.rem_u": 0x70,
    "i32.and": 0x71,
    "i32.or": 0x72,
    "i32.xor": 0x73,
    "i32.shl": 0x74,
    "i32.shr_s": 0x75,
    "i32.shr_u": 0x76,
    "i32.rotl": 0x77,
    "i32.rotr": 0x78,
    "i64.clz": 0x79,
    "i64.ctz": 0x7A,
    "i64.popcnt": 0x7B,
    "i64.add": 0x7C,
    "i64.sub": 0x7D,
    "i64.mul": 0x7E,
    "i64.div_s": 0x7F,
    "i64.div_u": 0x80,
    "i64.rem_s": 0x81,
    "i64.rem_u": 0x82,
    "i64.and": 0x83,
    "i64.or": 0x84,
    "i64.xor": 0x85,
    "i64.shl": 0x86,
    "i64.shr_s": 0x87,
    "i64.shr_u": 0x88,
    "i64.rotl": 0x89,
    "i64.rotr": 0x8A,
    "f32.abs": 0x8B,
    "f32.neg": 0x8C,
    "f32.ceil": 0x8D,
    "f32.floor": 0x8E,
    "f32.trunc": 0x8F,
    "f32.nearest": 0x90,
    "f32.sqrt": 0x91,
    "f32.add": 0x92,
    "f32.sub": 0x93,
    "f32.mul": 0x94,
    "f32.div": 0x95,
    "f32.min": 0x96,
    "f32.max": 0x97,
    "f32.copysign": 0x98,
    "f64.abs": 0x99,
    "f64.neg": 0x9A,
    "f64.ceil": 0x9B,
    "f64.floor": 0x9C,
    "f64.trunc": 0x9D,
    "f64.nearest": 0x9E,
    "f64.sqrt": 0x9F,
    "f64.add": 0xA0,
    "f64.sub": 0xA1,
    "f64.mul": 0xA2,
    "f64.div": 0xA3,
    "f64.min": 0xA4,
    "f64.max": 0xA5,
    "f64.copysign": 0xA6,
    "i32.wrap_i64": 0xA7,
    "i32.trunc_f32_s": 0xA8,
    "i32.trunc_f32_u": 0xA9,
    "i32.trunc_f64_s": 0xAA,
    "i32.trunc_f64_u": 0xAB,
    "i64.extend_i32_s": 0xAC,
    "i64.extend_i32_u": 0xAD,
    "i64.trunc_f32_s": 0xAE,
    "i64.trunc_f32_u": 0xAF,
    "i64.trunc_f64_s": 0xB0,
    "i64.trunc_f64_u": 0xB1,
    "f32.convert_i32_s": 0xB2,
    "f32.convert_i32_u": 0xB3,
    "f32.convert_i64_s": 0xB4,
    "f32.convert_i64_u": 0xB5,
    "f32.demote_f64": 0xB6,
    "f64.convert_i32_s": 0xB7,
    "f64.convert_i32_u": 0xB8,
    "f64.convert_i64_s": 0xB9,
    "f64.convert_i64_u": 0xBA,
    "f64.promote_f32": 0xBB,
    "i32.reinterpret_f32": 0xBC,
    "i64.reinterpret_f64": 0xBD,
    "f32.reinterpret_i32": 0xBE,
    "f64.reinterpret_i64": 0xBF,
    "i32.extend8_s": 0xC0,
    "i32.extend16_s": 0xC1,
    "i64.extend8_s": 0xC2,
    "i64.extend16_s": 0xC3,
    "i64.extend32_s": 0xC4,
    "ref.is_null": 0xD1,
    "ref.eq": 0xD3,
    "ref.as_non_null": 0xD4,
    "throw_ref": 0x0A,
}

SIMPLE_MISC_OPS: dict[str, int] = {
    "i32.trunc_sat_f32_s": 0,
    "i32.trunc_sat_f32_u": 1,
    "i32.trunc_sat_f64_s": 2,
    "i32.trunc_sat_f64_u": 3,
    "i64.trunc_sat_f32_s": 4,
    "i64.trunc_sat_f32_u": 5,
    "i64.trunc_sat_f64_s": 6,
    "i64.trunc_sat_f64_u": 7,
}

SIMPLE_GC_OPS: dict[str, int] = {
    "array.len": 15,
    "any.convert_extern": 26,
    "extern.convert_any": 27,
    "ref.i31": 28,
    "i31.get_s": 29,
    "i31.get_u": 30,
}

MEM_OPS: dict[str, tuple[int, int]] = {
    "i32.load": (0x28, 2),
    "i64.load": (0x29, 3),
    "f32.load": (0x2A, 2),
    "f64.load": (0x2B, 3),
    "i32.load8_s": (0x2C, 0),
    "i32.load8_u": (0x2D, 0),
    "i32.load16_s": (0x2E, 1),
    "i32.load16_u": (0x2F, 1),
    "i64.load8_s": (0x30, 0),
    "i64.load8_u": (0x31, 0),
    "i64.load16_s": (0x32, 1),
    "i64.load16_u": (0x33, 1),
    "i64.load32_s": (0x34, 2),
    "i64.load32_u": (0x35, 2),
    "i32.store": (0x36, 2),
    "i64.store": (0x37, 3),
    "f32.store": (0x38, 2),
    "f64.store": (0x39, 3),
    "i32.store8": (0x3A, 0),
    "i32.store16": (0x3B, 1),
    "i64.store8": (0x3C, 0),
    "i64.store16": (0x3D, 1),
    "i64.store32": (0x3E, 2),
}

SIMD_MEM_OPS: dict[str, tuple[int, int]] = {
    "v128.load": (0x00, 4),
    "v128.load8x8_s": (0x01, 3),
    "v128.load8x8_u": (0x02, 3),
    "v128.load16x4_s": (0x03, 3),
    "v128.load16x4_u": (0x04, 3),
    "v128.load32x2_s": (0x05, 3),
    "v128.load32x2_u": (0x06, 3),
    "v128.load8_splat": (0x07, 0),
    "v128.load16_splat": (0x08, 1),
    "v128.load32_splat": (0x09, 2),
    "v128.load64_splat": (0x0A, 3),
    "v128.store": (0x0B, 4),
    "v128.load32_zero": (0x5C, 2),
    "v128.load64_zero": (0x5D, 3),
}

SIMD_MEM_LANE_OPS: dict[str, tuple[int, int]] = {
    "v128.load8_lane": (0x54, 0),
    "v128.load16_lane": (0x55, 1),
    "v128.load32_lane": (0x56, 2),
    "v128.load64_lane": (0x57, 3),
    "v128.store8_lane": (0x58, 0),
    "v128.store16_lane": (0x59, 1),
    "v128.store32_lane": (0x5A, 2),
    "v128.store64_lane": (0x5B, 3),
}

SIMD_LANE_OPS: dict[str, int] = {
    "i8x16.extract_lane_s": 0x15,
    "i8x16.extract_lane_u": 0x16,
    "i8x16.replace_lane": 0x17,
    "i16x8.extract_lane_s": 0x18,
    "i16x8.extract_lane_u": 0x19,
    "i16x8.replace_lane": 0x1A,
    "i32x4.extract_lane": 0x1B,
    "i32x4.replace_lane": 0x1C,
    "i64x2.extract_lane": 0x1D,
    "i64x2.replace_lane": 0x1E,
    "f32x4.extract_lane": 0x1F,
    "f32x4.replace_lane": 0x20,
    "f64x2.extract_lane": 0x21,
    "f64x2.replace_lane": 0x22,
}

SIMPLE_SIMD_OPS: dict[str, int] = {
    "i8x16.swizzle": 0x0E,
    "i8x16.splat": 0x0F,
    "i16x8.splat": 0x10,
    "i32x4.splat": 0x11,
    "i64x2.splat": 0x12,
    "f32x4.splat": 0x13,
    "f64x2.splat": 0x14,
    "i8x16.eq": 0x23,
    "i8x16.ne": 0x24,
    "i8x16.lt_s": 0x25,
    "i8x16.lt_u": 0x26,
    "i8x16.gt_s": 0x27,
    "i8x16.gt_u": 0x28,
    "i8x16.le_s": 0x29,
    "i8x16.le_u": 0x2A,
    "i8x16.ge_s": 0x2B,
    "i8x16.ge_u": 0x2C,
    "i16x8.eq": 0x2D,
    "i16x8.ne": 0x2E,
    "i16x8.lt_s": 0x2F,
    "i16x8.lt_u": 0x30,
    "i16x8.gt_s": 0x31,
    "i16x8.gt_u": 0x32,
    "i16x8.le_s": 0x33,
    "i16x8.le_u": 0x34,
    "i16x8.ge_s": 0x35,
    "i16x8.ge_u": 0x36,
    "i32x4.eq": 0x37,
    "i32x4.ne": 0x38,
    "i32x4.lt_s": 0x39,
    "i32x4.lt_u": 0x3A,
    "i32x4.gt_s": 0x3B,
    "i32x4.gt_u": 0x3C,
    "i32x4.le_s": 0x3D,
    "i32x4.le_u": 0x3E,
    "i32x4.ge_s": 0x3F,
    "i32x4.ge_u": 0x40,
    "f32x4.eq": 0x41,
    "f32x4.ne": 0x42,
    "f32x4.lt": 0x43,
    "f32x4.gt": 0x44,
    "f32x4.le": 0x45,
    "f32x4.ge": 0x46,
    "f64x2.eq": 0x47,
    "f64x2.ne": 0x48,
    "f64x2.lt": 0x49,
    "f64x2.gt": 0x4A,
    "f64x2.le": 0x4B,
    "f64x2.ge": 0x4C,
    "v128.not": 0x4D,
    "v128.and": 0x4E,
    "v128.andnot": 0x4F,
    "v128.or": 0x50,
    "v128.xor": 0x51,
    "v128.bitselect": 0x52,
    "v128.any_true": 0x53,
    "f32x4.demote_f64x2_zero": 0x5E,
    "f64x2.promote_low_f32x4": 0x5F,
    "i8x16.abs": 0x60,
    "i8x16.neg": 0x61,
    "i8x16.popcnt": 0x62,
    "i8x16.all_true": 0x63,
    "i8x16.bitmask": 0x64,
    "i8x16.narrow_i16x8_s": 0x65,
    "i8x16.narrow_i16x8_u": 0x66,
    "f32x4.ceil": 0x67,
    "f32x4.floor": 0x68,
    "f32x4.trunc": 0x69,
    "f32x4.nearest": 0x6A,
    "i8x16.shl": 0x6B,
    "i8x16.shr_s": 0x6C,
    "i8x16.shr_u": 0x6D,
    "i8x16.add": 0x6E,
    "i8x16.add_sat_s": 0x6F,
    "i8x16.add_sat_u": 0x70,
    "i8x16.sub": 0x71,
    "i8x16.sub_sat_s": 0x72,
    "i8x16.sub_sat_u": 0x73,
    "f64x2.ceil": 0x74,
    "f64x2.floor": 0x75,
    "i8x16.min_s": 0x76,
    "i8x16.min_u": 0x77,
    "i8x16.max_s": 0x78,
    "i8x16.max_u": 0x79,
    "f64x2.trunc": 0x7A,
    "i8x16.avgr_u": 0x7B,
    "i16x8.extadd_pairwise_i8x16_s": 0x7C,
    "i16x8.extadd_pairwise_i8x16_u": 0x7D,
    "i32x4.extadd_pairwise_i16x8_s": 0x7E,
    "i32x4.extadd_pairwise_i16x8_u": 0x7F,
    "i16x8.abs": 0x80,
    "i16x8.neg": 0x81,
    "i16x8.q15mulr_sat_s": 0x82,
    "i16x8.all_true": 0x83,
    "i16x8.bitmask": 0x84,
    "i16x8.narrow_i32x4_s": 0x85,
    "i16x8.narrow_i32x4_u": 0x86,
    "i16x8.extend_low_i8x16_s": 0x87,
    "i16x8.extend_high_i8x16_s": 0x88,
    "i16x8.extend_low_i8x16_u": 0x89,
    "i16x8.extend_high_i8x16_u": 0x8A,
    "i16x8.shl": 0x8B,
    "i16x8.shr_s": 0x8C,
    "i16x8.shr_u": 0x8D,
    "i16x8.add": 0x8E,
    "i16x8.add_sat_s": 0x8F,
    "i16x8.add_sat_u": 0x90,
    "i16x8.sub": 0x91,
    "i16x8.sub_sat_s": 0x92,
    "i16x8.sub_sat_u": 0x93,
    "f64x2.nearest": 0x94,
    "i16x8.mul": 0x95,
    "i16x8.min_s": 0x96,
    "i16x8.min_u": 0x97,
    "i16x8.max_s": 0x98,
    "i16x8.max_u": 0x99,
    "i16x8.avgr_u": 0x9B,
    "i16x8.extmul_low_i8x16_s": 0x9C,
    "i16x8.extmul_high_i8x16_s": 0x9D,
    "i16x8.extmul_low_i8x16_u": 0x9E,
    "i16x8.extmul_high_i8x16_u": 0x9F,
    "i32x4.abs": 0xA0,
    "i32x4.neg": 0xA1,
    "i32x4.all_true": 0xA3,
    "i32x4.bitmask": 0xA4,
    "i32x4.extend_low_i16x8_s": 0xA7,
    "i32x4.extend_high_i16x8_s": 0xA8,
    "i32x4.extend_low_i16x8_u": 0xA9,
    "i32x4.extend_high_i16x8_u": 0xAA,
    "i32x4.shl": 0xAB,
    "i32x4.shr_s": 0xAC,
    "i32x4.shr_u": 0xAD,
    "i32x4.add": 0xAE,
    "i32x4.sub": 0xB1,
    "i32x4.mul": 0xB5,
    "i32x4.min_s": 0xB6,
    "i32x4.min_u": 0xB7,
    "i32x4.max_s": 0xB8,
    "i32x4.max_u": 0xB9,
    "i32x4.dot_i16x8_s": 0xBA,
    "i32x4.extmul_low_i16x8_s": 0xBC,
    "i32x4.extmul_high_i16x8_s": 0xBD,
    "i32x4.extmul_low_i16x8_u": 0xBE,
    "i32x4.extmul_high_i16x8_u": 0xBF,
    "i64x2.abs": 0xC0,
    "i64x2.neg": 0xC1,
    "i64x2.all_true": 0xC3,
    "i64x2.bitmask": 0xC4,
    "i64x2.extend_low_i32x4_s": 0xC7,
    "i64x2.extend_high_i32x4_s": 0xC8,
    "i64x2.extend_low_i32x4_u": 0xC9,
    "i64x2.extend_high_i32x4_u": 0xCA,
    "i64x2.shl": 0xCB,
    "i64x2.shr_s": 0xCC,
    "i64x2.shr_u": 0xCD,
    "i64x2.add": 0xCE,
    "i64x2.sub": 0xD1,
    "i64x2.mul": 0xD5,
    "i64x2.eq": 0xD6,
    "i64x2.ne": 0xD7,
    "i64x2.lt_s": 0xD8,
    "i64x2.gt_s": 0xD9,
    "i64x2.le_s": 0xDA,
    "i64x2.ge_s": 0xDB,
    "i64x2.extmul_low_i32x4_s": 0xDC,
    "i64x2.extmul_high_i32x4_s": 0xDD,
    "i64x2.extmul_low_i32x4_u": 0xDE,
    "i64x2.extmul_high_i32x4_u": 0xDF,
    "f32x4.abs": 0xE0,
    "f32x4.neg": 0xE1,
    "f32x4.sqrt": 0xE3,
    "f32x4.add": 0xE4,
    "f32x4.sub": 0xE5,
    "f32x4.mul": 0xE6,
    "f32x4.div": 0xE7,
    "f32x4.min": 0xE8,
    "f32x4.max": 0xE9,
    "f32x4.pmin": 0xEA,
    "f32x4.pmax": 0xEB,
    "f64x2.abs": 0xEC,
    "f64x2.neg": 0xED,
    "f64x2.sqrt": 0xEF,
    "f64x2.add": 0xF0,
    "f64x2.sub": 0xF1,
    "f64x2.mul": 0xF2,
    "f64x2.div": 0xF3,
    "f64x2.min": 0xF4,
    "f64x2.max": 0xF5,
    "f64x2.pmin": 0xF6,
    "f64x2.pmax": 0xF7,
    "i32x4.trunc_sat_f32x4_s": 0xF8,
    "i32x4.trunc_sat_f32x4_u": 0xF9,
    "f32x4.convert_i32x4_s": 0xFA,
    "f32x4.convert_i32x4_u": 0xFB,
    "i32x4.trunc_sat_f64x2_s_zero": 0xFC,
    "i32x4.trunc_sat_f64x2_u_zero": 0xFD,
    "f64x2.convert_low_i32x4_s": 0xFE,
    "f64x2.convert_low_i32x4_u": 0xFF,
    # Relaxed SIMD (0x100..=0x113)
    "i8x16.relaxed_swizzle": 0x100,
    "i32x4.relaxed_trunc_f32x4_s": 0x101,
    "i32x4.relaxed_trunc_f32x4_u": 0x102,
    "i32x4.relaxed_trunc_f64x2_s_zero": 0x103,
    "i32x4.relaxed_trunc_f64x2_u_zero": 0x104,
    "f32x4.relaxed_madd": 0x105,
    "f32x4.relaxed_nmadd": 0x106,
    "f64x2.relaxed_madd": 0x107,
    "f64x2.relaxed_nmadd": 0x108,
    "i8x16.relaxed_laneselect": 0x109,
    "i16x8.relaxed_laneselect": 0x10A,
    "i32x4.relaxed_laneselect": 0x10B,
    "i64x2.relaxed_laneselect": 0x10C,
    "f32x4.relaxed_min": 0x10D,
    "f32x4.relaxed_max": 0x10E,
    "f64x2.relaxed_min": 0x10F,
    "f64x2.relaxed_max": 0x110,
    "i16x8.relaxed_q15mulr_s": 0x111,
    "i16x8.relaxed_dot_i8x16_i7x16_s": 0x112,
    "i32x4.relaxed_dot_i8x16_i7x16_add_s": 0x113,
}

ABS_HEAP_TYPES: dict[str, int] = {
    "func": 0x70,
    "extern": 0x6F,
    "any": 0x6E,
    "eq": 0x6D,
    "i31": 0x6C,
    "struct": 0x6B,
    "array": 0x6A,
    "exn": 0x69,
    "none": 0x71,
    "noextern": 0x72,
    "nofunc": 0x73,
    "noexn": 0x74,
}

SHORTHAND_REF_TYPES: dict[str, int] = {
    "funcref": 0x70,
    "externref": 0x6F,
    "anyref": 0x6E,
    "eqref": 0x6D,
    "i31ref": 0x6C,
    "structref": 0x6B,
    "arrayref": 0x6A,
    "exnref": 0x69,
    "nullref": 0x71,
    "nullexternref": 0x72,
    "nullfuncref": 0x73,
    "nullexnref": 0x74,
}

NUMERIC_TYPES: dict[str, int] = {
    "i32": 0x7F,
    "i64": 0x7E,
    "f32": 0x7D,
    "f64": 0x7C,
    "v128": 0x7B,
}


def is_atom(node: Any, text: str | None = None) -> bool:
    if not isinstance(node, Atom):
        return False
    return text is None or node.text == text


def is_id(node: Any) -> bool:
    return isinstance(node, Atom) and node.text.startswith("$")


def is_list(node: Any, head: str | None = None) -> bool:
    if not isinstance(node, list) or not node:
        return False
    return head is None or is_atom(node[0], head)


# ---------------------------------------------------------------------------
# WAT -> Wasm 3.0 Binary Module Compiler
# ---------------------------------------------------------------------------


@dataclass
class RecGroup:
    subtypes: list[bytes] = field(default_factory=list)
    explicit_rec: bool = False


class ModuleCompiler:
    def __init__(self) -> None:
        self.type_ids: dict[str, int] = {}
        self.func_ids: dict[str, int] = {}
        self.table_ids: dict[str, int] = {}
        self.mem_ids: dict[str, int] = {}
        self.global_ids: dict[str, int] = {}
        self.tag_ids: dict[str, int] = {}
        self.elem_ids: dict[str, int] = {}
        self.data_ids: dict[str, int] = {}
        self.struct_fields: dict[int, dict[str, int]] = {}
        self.func_param_ids: dict[int, dict[str, int]] = {}
        self.type_param_ids: dict[int, dict[str, int]] = {}

        self.rec_groups: list[RecGroup] = []
        # Map canonical (params_bytes, results_bytes) -> type index for implicit func types
        self.func_type_sig_map: dict[tuple[bytes, bytes], int] = {}
        self.type_count: int = 0
        self.type_sigs: dict[int, tuple[bytes, bytes]] = {}

        self.imports: list[bytes] = []
        self.func_types: list[int] = []
        self.func_bodies: list[bytes] = []
        self.tables: list[bytes] = []
        self.memories: list[bytes] = []
        self.globals: list[bytes] = []
        self.tags: list[bytes] = []
        self.exports: list[bytes] = []
        self.start: int | None = None
        self.elems: list[bytes] = []
        self.datas: list[bytes] = []
        self.needs_data_count: bool = False

        self.imported_funcs = 0
        self.imported_tables = 0
        self.imported_mems = 0
        self.imported_globals = 0
        self.imported_tags = 0

    def resolve(self, table: dict[str, int], node: Any, kind: str) -> int:
        if not isinstance(node, Atom):
            raise ParseError(f"expected {kind} index, got {node!r}")
        if node.text.startswith("$"):
            if node.text not in table:
                raise ParseError(f"unknown {kind} identifier {node.text}")
            return table[node.text]
        return parse_u32(node.text)

    def enc_heaptype(self, node: Any) -> bytes:
        if isinstance(node, Atom):
            if node.text in ABS_HEAP_TYPES:
                return bytes([ABS_HEAP_TYPES[node.text]])
            idx = self.resolve(self.type_ids, node, "type")
            return sleb(idx)
        raise ParseError(f"invalid heaptype: {node!r}")

    def enc_valtype(self, node: Any) -> bytes:
        if isinstance(node, Atom):
            if node.text in NUMERIC_TYPES:
                return bytes([NUMERIC_TYPES[node.text]])
            if node.text in SHORTHAND_REF_TYPES:
                return bytes([SHORTHAND_REF_TYPES[node.text]])
            raise ParseError(f"unknown valtype: {node.text}")
        if is_list(node, "ref"):
            if len(node) == 3 and is_atom(node[1], "null"):
                return bytes([0x63]) + self.enc_heaptype(node[2])
            if len(node) == 2:
                return bytes([0x64]) + self.enc_heaptype(node[1])
        raise ParseError(f"invalid valtype: {node!r}")

    def enc_reftype_parts(self, node: Any) -> tuple[bool, bytes]:
        if isinstance(node, Atom) and node.text in SHORTHAND_REF_TYPES:
            return True, bytes([SHORTHAND_REF_TYPES[node.text]])
        if is_list(node, "ref"):
            if len(node) == 3 and is_atom(node[1], "null"):
                return True, self.enc_heaptype(node[2])
            if len(node) == 2:
                return False, self.enc_heaptype(node[1])
        raise ParseError(f"invalid reftype: {node!r}")

    def enc_storagetype(self, node: Any) -> bytes:
        if is_atom(node, "i8"):
            return bytes([0x78])
        if is_atom(node, "i16"):
            return bytes([0x77])
        return self.enc_valtype(node)

    def enc_fieldtype(self, node: Any) -> bytes:
        if is_list(node, "mut") and len(node) == 2:
            return self.enc_storagetype(node[1]) + bytes([1])
        return self.enc_storagetype(node) + bytes([0])

    def parse_params_results(
        self, items: list[Any], start: int = 0
    ) -> tuple[list[bytes], list[bytes], dict[str, int], int]:
        params: list[bytes] = []
        results: list[bytes] = []
        param_names: dict[str, int] = {}
        i = start
        while i < len(items):
            item = items[i]
            if is_list(item, "param"):
                if len(item) >= 2 and is_id(item[1]):
                    if len(item) != 3:
                        raise ParseError("named param must have one type")
                    param_names[item[1].text] = len(params)
                    params.append(self.enc_valtype(item[2]))
                else:
                    for sub in item[1:]:
                        params.append(self.enc_valtype(sub))
                i += 1
            elif is_list(item, "result"):
                for sub in item[1:]:
                    results.append(self.enc_valtype(sub))
                i += 1
            else:
                break
        return params, results, param_names, i

    def intern_func_type(self, params: list[bytes], results: list[bytes]) -> int:
        sig = (b"".join(params), b"".join(results))
        if sig in self.func_type_sig_map:
            return self.func_type_sig_map[sig]
        idx = self.type_count
        self.type_count += 1
        body = bytes([0x60]) + enc_vec(params) + enc_vec(results)
        self.rec_groups.append(RecGroup(subtypes=[body], explicit_rec=False))
        self.func_type_sig_map[sig] = idx
        self.type_sigs[idx] = sig
        return idx

    def parse_typeuse(
        self, items: list[Any], start: int = 0
    ) -> tuple[int, dict[str, int], int]:
        i = start
        explicit_idx: int | None = None
        if i < len(items) and is_list(items[i], "type"):
            explicit_idx = self.resolve(self.type_ids, items[i][1], "type")
            i += 1
        params, results, param_names, i = self.parse_params_results(items, i)
        if explicit_idx is not None:
            if not param_names and explicit_idx in self.type_param_ids:
                param_names = dict(self.type_param_ids[explicit_idx])
            return explicit_idx, param_names, i
        idx = self.intern_func_type(params, results)
        return idx, param_names, i

    def enc_comptype(self, node: Any, type_idx: int) -> bytes:
        if is_list(node, "func"):
            params, results, pnames, _ = self.parse_params_results(node, 1)
            if pnames:
                self.type_param_ids[type_idx] = pnames
            sig = (b"".join(params), b"".join(results))
            self.type_sigs[type_idx] = sig
            return bytes([0x60]) + enc_vec(params) + enc_vec(results)
        if is_list(node, "struct"):
            fields: list[bytes] = []
            fnames: dict[str, int] = {}
            for item in node[1:]:
                if not is_list(item, "field"):
                    raise ParseError(f"expected field in struct: {item!r}")
                if len(item) >= 2 and is_id(item[1]):
                    fnames[item[1].text] = len(fields)
                    fields.append(self.enc_fieldtype(item[2]))
                else:
                    for sub in item[1:]:
                        fields.append(self.enc_fieldtype(sub))
            self.struct_fields[type_idx] = fnames
            return bytes([0x5F]) + enc_vec(fields)
        if is_list(node, "array"):
            if len(node) != 2:
                raise ParseError(f"invalid array type: {node!r}")
            ft = node[1]
            if is_list(ft, "field"):
                ft = ft[2] if len(ft) == 3 and is_id(ft[1]) else ft[1]
            return bytes([0x5E]) + self.enc_fieldtype(ft)
        raise ParseError(f"unknown composite type: {node!r}")

    def enc_subtype(self, node: Any, type_idx: int, in_rec: bool) -> bytes:
        if is_list(node, "sub"):
            pos = 1
            is_final = False
            if pos < len(node) and is_atom(node[pos], "final"):
                is_final = True
                pos += 1
            supers: list[bytes] = []
            while pos < len(node) - 1:
                supers.append(uleb(self.resolve(self.type_ids, node[pos], "type")))
                pos += 1
            comp = self.enc_comptype(node[pos], type_idx)
            if is_final and not supers:
                return comp
            prefix = 0x4F if is_final else 0x50
            return bytes([prefix]) + enc_vec(supers) + comp
        comp = self.enc_comptype(node, type_idx)
        # Register standalone final func type in implicit sig map
        if not in_rec and comp.startswith(b"\x60") and type_idx in self.type_sigs:
            sig = self.type_sigs[type_idx]
            if sig not in self.func_type_sig_map:
                self.func_type_sig_map[sig] = type_idx
        return comp

    def parse_limits(
        self, items: list[Any], pos: int, allow_shared: bool = False
    ) -> tuple[bytes, int, bool]:
        is_64 = False
        if pos < len(items) and is_atom(items[pos], "i64"):
            is_64 = True
            pos += 1
        elif pos < len(items) and is_atom(items[pos], "i32"):
            pos += 1
        min_val = parse_u64(items[pos].text)
        pos += 1
        max_val: int | None = None
        if pos < len(items) and isinstance(items[pos], Atom) and not items[pos].text.startswith("$"):
            if items[pos].text[0].isdigit():
                max_val = parse_u64(items[pos].text)
                pos += 1
        shared = False
        if allow_shared and pos < len(items) and is_atom(items[pos], "shared"):
            shared = True
            pos += 1
        flags = 0
        if max_val is not None:
            flags |= 0x01
        if shared:
            flags |= 0x02
        if is_64:
            flags |= 0x04
        out = bytes([flags]) + uleb(min_val)
        if max_val is not None:
            out += uleb(max_val)
        return out, pos, is_64

    def parse_memarg(
        self, items: list[Any], pos: int, default_align: int, has_lane: bool = False
    ) -> tuple[bytes, int]:
        mem_idx = 0
        if pos < len(items) and isinstance(items[pos], Atom):
            t = items[pos].text
            is_mem_candidate = t.startswith("$") or (t[0].isdigit() and "=" not in t)
            if is_mem_candidate:
                if has_lane:
                    # Only consume as mem_idx when followed by offset=/align= or another lane atom.
                    has_more = (
                        pos + 1 < len(items)
                        and isinstance(items[pos + 1], Atom)
                        and (
                            items[pos + 1].text.startswith(("offset=", "align="))
                            or items[pos + 1].text[0].isdigit()
                        )
                    )
                    if has_more:
                        mem_idx = self.resolve(self.mem_ids, items[pos], "memory")
                        pos += 1
                else:
                    mem_idx = self.resolve(self.mem_ids, items[pos], "memory")
                    pos += 1
        offset = 0
        align_bytes: int | None = None
        while pos < len(items) and isinstance(items[pos], Atom):
            t = items[pos].text
            if t.startswith("offset="):
                offset = parse_u64(t[7:])
                pos += 1
            elif t.startswith("align="):
                align_bytes = parse_u64(t[6:])
                pos += 1
            else:
                break
        if align_bytes is None:
            align_exp = default_align
        else:
            if align_bytes == 0 or (align_bytes & (align_bytes - 1)) != 0:
                raise ParseError(f"invalid alignment {align_bytes}")
            align_exp = align_bytes.bit_length() - 1
        if mem_idx != 0:
            return uleb(align_exp | 0x40) + uleb(mem_idx) + uleb(offset), pos
        return uleb(align_exp) + uleb(offset), pos

    def parse_v128_const(self, items: list[Any], pos: int) -> tuple[bytes, int]:
        if pos >= len(items) or not isinstance(items[pos], Atom):
            raise ParseError("expected v128 shape")
        shape = items[pos].text
        pos += 1
        buf = bytearray()
        if shape == "i8x16":
            for k in range(16):
                v = parse_int(items[pos + k].text, 8) & 0xFF
                buf.append(v)
            return bytes(buf), pos + 16
        if shape == "i16x8":
            for k in range(8):
                v = parse_int(items[pos + k].text, 16) & 0xFFFF
                buf.extend(struct.pack("<H", v))
            return bytes(buf), pos + 8
        if shape == "i32x4":
            for k in range(4):
                v = parse_int(items[pos + k].text, 32) & 0xFFFFFFFF
                buf.extend(struct.pack("<I", v))
            return bytes(buf), pos + 4
        if shape == "i64x2":
            for k in range(2):
                v = parse_int(items[pos + k].text, 64) & 0xFFFFFFFFFFFFFFFF
                buf.extend(struct.pack("<Q", v))
            return bytes(buf), pos + 2
        if shape == "f32x4":
            for k in range(4):
                bits = parse_float_bits(items[pos + k].text, 32)
                buf.extend(struct.pack("<I", bits))
            return bytes(buf), pos + 4
        if shape == "f64x2":
            for k in range(2):
                bits = parse_float_bits(items[pos + k].text, 64)
                buf.extend(struct.pack("<Q", bits))
            return bytes(buf), pos + 2
        raise ParseError(f"unknown v128 shape: {shape}")

    def parse_blocktype(self, items: list[Any], pos: int) -> tuple[bytes, int]:
        if pos < len(items) and is_list(items[pos], "type"):
            idx, _, pos = self.parse_typeuse(items, pos)
            return sleb(idx), pos
        params, results, _, new_pos = self.parse_params_results(items, pos)
        if not params and not results:
            return bytes([0x40]), new_pos
        if not params and len(results) == 1:
            return results[0], new_pos
        idx = self.intern_func_type(params, results)
        return sleb(idx), new_pos

    def resolve_label(self, labels: list[str | None], node: Any) -> int:
        if not isinstance(node, Atom):
            raise ParseError(f"invalid label: {node!r}")
        if node.text.startswith("$"):
            for depth, name in enumerate(reversed(labels)):
                if name == node.text:
                    return depth
            raise ParseError(f"unknown label {node.text}")
        return parse_u32(node.text)

    def compile_expr(
        self,
        items: list[Any],
        local_ids: dict[str, int],
        labels: list[str | None],
        emit_end: bool = True,
    ) -> bytes:
        out = bytearray()
        self._emit_instrs(items, local_ids, labels, out)
        if emit_end:
            out.append(0x0B)
        return bytes(out)

    def _emit_instrs(
        self,
        items: list[Any],
        local_ids: dict[str, int],
        labels: list[str | None],
        out: bytearray,
    ) -> None:
        i = 0
        n = len(items)
        while i < n:
            node = items[i]
            if isinstance(node, list):
                self._emit_folded(node, local_ids, labels, out)
                i += 1
                continue
            if not isinstance(node, Atom):
                raise ParseError(f"unexpected node in instructions: {node!r}")
            op = node.text
            i += 1
            i = self._emit_plain_op(op, items, i, local_ids, labels, out)

    def _emit_folded(
        self,
        expr: list[Any],
        local_ids: dict[str, int],
        labels: list[str | None],
        out: bytearray,
    ) -> None:
        if not expr or not isinstance(expr[0], Atom):
            raise ParseError(f"invalid folded instruction: {expr!r}")
        op = expr[0].text
        if op in ("block", "loop"):
            pos = 1
            lbl: str | None = None
            if pos < len(expr) and is_id(expr[pos]):
                lbl = expr[pos].text
                pos += 1
            bt, pos = self.parse_blocktype(expr, pos)
            out.append(0x02 if op == "block" else 0x03)
            out.extend(bt)
            labels.append(lbl)
            self._emit_instrs(expr[pos:], local_ids, labels, out)
            labels.pop()
            out.append(0x0B)
            return
        if op == "if":
            pos = 1
            lbl = None
            if pos < len(expr) and is_id(expr[pos]):
                lbl = expr[pos].text
                pos += 1
            bt, pos = self.parse_blocktype(expr, pos)
            # Folded condition expressions precede (then ...)
            cond_exprs: list[Any] = []
            while pos < len(expr) and not is_list(expr[pos], "then"):
                cond_exprs.append(expr[pos])
                pos += 1
            for c in cond_exprs:
                self._emit_folded(c, local_ids, labels, out)
            out.append(0x04)
            out.extend(bt)
            labels.append(lbl)
            if pos < len(expr) and is_list(expr[pos], "then"):
                self._emit_instrs(expr[pos][1:], local_ids, labels, out)
                pos += 1
            if pos < len(expr) and is_list(expr[pos], "else"):
                out.append(0x05)
                self._emit_instrs(expr[pos][1:], local_ids, labels, out)
                pos += 1
            labels.pop()
            out.append(0x0B)
            return
        if op == "try_table":
            pos = 1
            lbl = None
            if pos < len(expr) and is_id(expr[pos]):
                lbl = expr[pos].text
                pos += 1
            bt, pos = self.parse_blocktype(expr, pos)
            catches, pos = self._parse_catches(expr, pos, labels)
            out.append(0x1F)
            out.extend(bt)
            out.extend(enc_vec(catches))
            labels.append(lbl)
            self._emit_instrs(expr[pos:], local_ids, labels, out)
            labels.pop()
            out.append(0x0B)
            return

        # General folded instruction: split immediates vs trailing folded operand S-exprs.
        # Carefully distinguish immediate S-exprs (`(type ...)`, `(param ...)`,
        # `(result ...)`, `(ref ...)`).
        imm_end = self._find_folded_imm_end(op, expr)
        for arg in expr[imm_end:]:
            if isinstance(arg, list):
                self._emit_folded(arg, local_ids, labels, out)
            else:
                raise ParseError(f"unexpected non-list folded operand {arg!r} in {op}")
        next_pos = self._emit_plain_op(op, expr, 1, local_ids, labels, out)
        if next_pos != imm_end:
            raise ParseError(f"folded immediate mismatch for {op}: {next_pos} != {imm_end}")

    def _find_folded_imm_end(self, op: str, expr: list[Any]) -> int:
        pos = 1
        n = len(expr)
        if op in ("call_indirect", "return_call_indirect"):
            if pos < n and isinstance(expr[pos], Atom):
                pos += 1
            if pos < n and is_list(expr[pos], "type"):
                pos += 1
            while pos < n and (is_list(expr[pos], "param") or is_list(expr[pos], "result")):
                pos += 1
            return pos
        if op == "select":
            while pos < n and is_list(expr[pos], "result"):
                pos += 1
            return pos
        if op in ("ref.test", "ref.cast"):
            return pos + 1
        if op in ("br_on_cast", "br_on_cast_fail"):
            return pos + 3
        if op == "v128.const":
            shape = expr[1].text if pos < n and isinstance(expr[1], Atom) else ""
            counts = {"i8x16": 16, "i16x8": 8, "i32x4": 4, "i64x2": 2, "f32x4": 4, "f64x2": 2}
            return pos + 1 + counts.get(shape, 0)
        if op == "i8x16.shuffle":
            return pos + 16
        while pos < n and isinstance(expr[pos], Atom):
            pos += 1
        return pos

    def _parse_catches(
        self, items: list[Any], pos: int, labels: list[str | None]
    ) -> tuple[list[bytes], int]:
        catches: list[bytes] = []
        while pos < len(items) and isinstance(items[pos], list) and items[pos]:
            head = items[pos][0]
            if not isinstance(head, Atom):
                break
            ck = head.text
            if ck == "catch":
                tag = self.resolve(self.tag_ids, items[pos][1], "tag")
                lbl = self.resolve_label(labels, items[pos][2])
                catches.append(bytes([0x00]) + uleb(tag) + uleb(lbl))
                pos += 1
            elif ck == "catch_ref":
                tag = self.resolve(self.tag_ids, items[pos][1], "tag")
                lbl = self.resolve_label(labels, items[pos][2])
                catches.append(bytes([0x01]) + uleb(tag) + uleb(lbl))
                pos += 1
            elif ck == "catch_all":
                lbl = self.resolve_label(labels, items[pos][1])
                catches.append(bytes([0x02]) + uleb(lbl))
                pos += 1
            elif ck == "catch_all_ref":
                lbl = self.resolve_label(labels, items[pos][1])
                catches.append(bytes([0x03]) + uleb(lbl))
                pos += 1
            else:
                break
        return catches, pos

    def _emit_plain_op(
        self,
        op: str,
        items: list[Any],
        pos: int,
        local_ids: dict[str, int],
        labels: list[str | None],
        out: bytearray,
    ) -> int:
        if op in SIMPLE_CORE_OPS:
            out.append(SIMPLE_CORE_OPS[op])
            return pos
        if op in SIMPLE_MISC_OPS:
            out.append(0xFC)
            out.extend(uleb(SIMPLE_MISC_OPS[op]))
            return pos
        if op in SIMPLE_GC_OPS:
            out.append(0xFB)
            out.extend(uleb(SIMPLE_GC_OPS[op]))
            return pos
        if op in SIMPLE_SIMD_OPS:
            out.append(0xFD)
            out.extend(uleb(SIMPLE_SIMD_OPS[op]))
            return pos
        if op in MEM_OPS:
            code, dalign = MEM_OPS[op]
            memarg, pos = self.parse_memarg(items, pos, dalign)
            out.append(code)
            out.extend(memarg)
            return pos
        if op in SIMD_MEM_OPS:
            code, dalign = SIMD_MEM_OPS[op]
            memarg, pos = self.parse_memarg(items, pos, dalign)
            out.append(0xFD)
            out.extend(uleb(code))
            out.extend(memarg)
            return pos
        if op in SIMD_MEM_LANE_OPS:
            code, dalign = SIMD_MEM_LANE_OPS[op]
            memarg, pos = self.parse_memarg(items, pos, dalign, has_lane=True)
            lane = parse_u32(items[pos].text)
            pos += 1
            out.append(0xFD)
            out.extend(uleb(code))
            out.extend(memarg)
            out.append(lane & 0xFF)
            return pos
        if op in SIMD_LANE_OPS:
            lane = parse_u32(items[pos].text)
            pos += 1
            out.append(0xFD)
            out.extend(uleb(SIMD_LANE_OPS[op]))
            out.append(lane & 0xFF)
            return pos

        # Structured control (unfolded)
        if op in ("block", "loop", "if"):
            lbl: str | None = None
            if pos < len(items) and is_id(items[pos]):
                lbl = items[pos].text
                pos += 1
            bt, pos = self.parse_blocktype(items, pos)
            out.append({"block": 0x02, "loop": 0x03, "if": 0x04}[op])
            out.extend(bt)
            labels.append(lbl)
            return pos
        if op == "try_table":
            lbl = None
            if pos < len(items) and is_id(items[pos]):
                lbl = items[pos].text
                pos += 1
            bt, pos = self.parse_blocktype(items, pos)
            catches, pos = self._parse_catches(items, pos, labels)
            out.append(0x1F)
            out.extend(bt)
            out.extend(enc_vec(catches))
            labels.append(lbl)
            return pos
        if op == "else":
            if pos < len(items) and is_id(items[pos]):
                pos += 1
            out.append(0x05)
            return pos
        if op == "end":
            if pos < len(items) and is_id(items[pos]):
                pos += 1
            if labels:
                labels.pop()
            out.append(0x0B)
            return pos

        # Branches & calls
        if op in ("br", "br_if", "br_on_null", "br_on_non_null"):
            lbl_idx = self.resolve_label(labels, items[pos])
            pos += 1
            out.append({"br": 0x0C, "br_if": 0x0D, "br_on_null": 0xD5, "br_on_non_null": 0xD6}[op])
            out.extend(uleb(lbl_idx))
            return pos
        if op == "br_table":
            tgts: list[int] = []
            while pos < len(items) and isinstance(items[pos], Atom):
                t = items[pos].text
                if t.startswith("$") or t[0].isdigit():
                    tgts.append(self.resolve_label(labels, items[pos]))
                    pos += 1
                else:
                    break
            if not tgts:
                raise ParseError("br_table without targets")
            default_lbl = tgts.pop()
            out.append(0x0E)
            out.extend(enc_vec([uleb(x) for x in tgts]))
            out.extend(uleb(default_lbl))
            return pos
        if op in ("call", "return_call"):
            fn = self.resolve(self.func_ids, items[pos], "func")
            pos += 1
            out.append(0x10 if op == "call" else 0x12)
            out.extend(uleb(fn))
            return pos
        if op in ("call_indirect", "return_call_indirect"):
            tbl = 0
            if pos < len(items) and isinstance(items[pos], Atom):
                t = items[pos].text
                if t.startswith("$") or t[0].isdigit():
                    tbl = self.resolve(self.table_ids, items[pos], "table")
                    pos += 1
            ty_idx, _, pos = self.parse_typeuse(items, pos)
            out.append(0x11 if op == "call_indirect" else 0x13)
            out.extend(uleb(ty_idx))
            out.extend(uleb(tbl))
            return pos
        if op in ("call_ref", "return_call_ref"):
            ty_idx = self.resolve(self.type_ids, items[pos], "type")
            pos += 1
            out.append(0x14 if op == "call_ref" else 0x15)
            out.extend(uleb(ty_idx))
            return pos
        if op == "throw":
            tag = self.resolve(self.tag_ids, items[pos], "tag")
            pos += 1
            out.append(0x08)
            out.extend(uleb(tag))
            return pos

        # Select
        if op == "select":
            res_types: list[bytes] = []
            while pos < len(items) and is_list(items[pos], "result"):
                for sub in items[pos][1:]:
                    res_types.append(self.enc_valtype(sub))
                pos += 1
            if res_types:
                out.append(0x1C)
                out.extend(enc_vec(res_types))
            else:
                out.append(0x1B)
            return pos

        # Variables & tables
        if op in ("local.get", "local.set", "local.tee"):
            idx = self.resolve(local_ids, items[pos], "local")
            pos += 1
            out.append({"local.get": 0x20, "local.set": 0x21, "local.tee": 0x22}[op])
            out.extend(uleb(idx))
            return pos
        if op in ("global.get", "global.set"):
            idx = self.resolve(self.global_ids, items[pos], "global")
            pos += 1
            out.append(0x23 if op == "global.get" else 0x24)
            out.extend(uleb(idx))
            return pos
        if op in ("table.get", "table.set", "table.grow", "table.size", "table.fill"):
            tbl = 0
            if pos < len(items) and isinstance(items[pos], Atom):
                t = items[pos].text
                if t.startswith("$") or t[0].isdigit():
                    tbl = self.resolve(self.table_ids, items[pos], "table")
                    pos += 1
            if op == "table.get":
                out.append(0x25)
                out.extend(uleb(tbl))
            elif op == "table.set":
                out.append(0x26)
                out.extend(uleb(tbl))
            else:
                out.append(0xFC)
                out.extend(uleb({"table.grow": 15, "table.size": 16, "table.fill": 17}[op]))
                out.extend(uleb(tbl))
            return pos
        if op == "table.init":
            # table.init $t? $e
            if (
                pos + 1 < len(items)
                and isinstance(items[pos], Atom)
                and isinstance(items[pos + 1], Atom)
                and (items[pos + 1].text.startswith("$") or items[pos + 1].text[0].isdigit())
            ):
                tbl = self.resolve(self.table_ids, items[pos], "table")
                elem = self.resolve(self.elem_ids, items[pos + 1], "elem")
                pos += 2
            else:
                tbl = 0
                elem = self.resolve(self.elem_ids, items[pos], "elem")
                pos += 1
            out.append(0xFC)
            out.extend(uleb(12))
            out.extend(uleb(elem))
            out.extend(uleb(tbl))
            return pos
        if op == "elem.drop":
            elem = self.resolve(self.elem_ids, items[pos], "elem")
            pos += 1
            out.append(0xFC)
            out.extend(uleb(13))
            out.extend(uleb(elem))
            return pos
        if op == "table.copy":
            dst, src = 0, 0
            if (
                pos + 1 < len(items)
                and isinstance(items[pos], Atom)
                and isinstance(items[pos + 1], Atom)
                and (items[pos].text.startswith("$") or items[pos].text[0].isdigit())
                and (items[pos + 1].text.startswith("$") or items[pos + 1].text[0].isdigit())
            ):
                dst = self.resolve(self.table_ids, items[pos], "table")
                src = self.resolve(self.table_ids, items[pos + 1], "table")
                pos += 2
            out.append(0xFC)
            out.extend(uleb(14))
            out.extend(uleb(dst))
            out.extend(uleb(src))
            return pos

        # Memory ops
        if op in ("memory.size", "memory.grow", "memory.fill"):
            mem = 0
            if pos < len(items) and isinstance(items[pos], Atom):
                t = items[pos].text
                if t.startswith("$") or t[0].isdigit():
                    mem = self.resolve(self.mem_ids, items[pos], "memory")
                    pos += 1
            if op == "memory.size":
                out.append(0x3F)
                out.extend(uleb(mem))
            elif op == "memory.grow":
                out.append(0x40)
                out.extend(uleb(mem))
            else:
                out.append(0xFC)
                out.extend(uleb(11))
                out.extend(uleb(mem))
            return pos
        if op == "memory.init":
            self.needs_data_count = True
            if (
                pos + 1 < len(items)
                and isinstance(items[pos], Atom)
                and isinstance(items[pos + 1], Atom)
                and (items[pos + 1].text.startswith("$") or items[pos + 1].text[0].isdigit())
            ):
                mem = self.resolve(self.mem_ids, items[pos], "memory")
                data = self.resolve(self.data_ids, items[pos + 1], "data")
                pos += 2
            else:
                mem = 0
                data = self.resolve(self.data_ids, items[pos], "data")
                pos += 1
            out.append(0xFC)
            out.extend(uleb(8))
            out.extend(uleb(data))
            out.extend(uleb(mem))
            return pos
        if op == "data.drop":
            self.needs_data_count = True
            data = self.resolve(self.data_ids, items[pos], "data")
            pos += 1
            out.append(0xFC)
            out.extend(uleb(9))
            out.extend(uleb(data))
            return pos
        if op == "memory.copy":
            dst, src = 0, 0
            if (
                pos + 1 < len(items)
                and isinstance(items[pos], Atom)
                and isinstance(items[pos + 1], Atom)
                and (items[pos].text.startswith("$") or items[pos].text[0].isdigit())
                and (items[pos + 1].text.startswith("$") or items[pos + 1].text[0].isdigit())
            ):
                dst = self.resolve(self.mem_ids, items[pos], "memory")
                src = self.resolve(self.mem_ids, items[pos + 1], "memory")
                pos += 2
            out.append(0xFC)
            out.extend(uleb(10))
            out.extend(uleb(dst))
            out.extend(uleb(src))
            return pos

        # Constants & refs
        if op == "i32.const":
            val = parse_int(items[pos].text, 32)
            pos += 1
            out.append(0x41)
            out.extend(sleb(val))
            return pos
        if op == "i64.const":
            val = parse_int(items[pos].text, 64)
            pos += 1
            out.append(0x42)
            out.extend(sleb(val))
            return pos
        if op == "f32.const":
            bits = parse_float_bits(items[pos].text, 32)
            pos += 1
            out.append(0x43)
            out.extend(struct.pack("<I", bits))
            return pos
        if op == "f64.const":
            bits = parse_float_bits(items[pos].text, 64)
            pos += 1
            out.append(0x44)
            out.extend(struct.pack("<Q", bits))
            return pos
        if op == "ref.null":
            ht = self.enc_heaptype(items[pos])
            pos += 1
            out.append(0xD0)
            out.extend(ht)
            return pos
        if op == "ref.func":
            fn = self.resolve(self.func_ids, items[pos], "func")
            pos += 1
            out.append(0xD2)
            out.extend(uleb(fn))
            return pos

        # SIMD special immediates
        if op == "v128.const":
            raw16, pos = self.parse_v128_const(items, pos)
            out.append(0xFD)
            out.extend(uleb(0x0C))
            out.extend(raw16)
            return pos
        if op == "i8x16.shuffle":
            lanes = bytes(parse_u32(items[pos + k].text) & 0xFF for k in range(16))
            pos += 16
            out.append(0xFD)
            out.extend(uleb(0x0D))
            out.extend(lanes)
            return pos

        # GC instructions with immediates
        if op in ("struct.new", "struct.new_default"):
            ty = self.resolve(self.type_ids, items[pos], "type")
            pos += 1
            out.append(0xFB)
            out.extend(uleb(0 if op == "struct.new" else 1))
            out.extend(uleb(ty))
            return pos
        if op in ("struct.get", "struct.get_s", "struct.get_u", "struct.set"):
            ty = self.resolve(self.type_ids, items[pos], "type")
            fmap = self.struct_fields.get(ty, {})
            fld = self.resolve(fmap, items[pos + 1], "field")
            pos += 2
            code = {"struct.get": 2, "struct.get_s": 3, "struct.get_u": 4, "struct.set": 5}[op]
            out.append(0xFB)
            out.extend(uleb(code))
            out.extend(uleb(ty))
            out.extend(uleb(fld))
            return pos
        if op in ("array.new", "array.new_default", "array.get", "array.get_s", "array.get_u", "array.set", "array.fill"):
            ty = self.resolve(self.type_ids, items[pos], "type")
            pos += 1
            code = {
                "array.new": 6,
                "array.new_default": 7,
                "array.get": 11,
                "array.get_s": 12,
                "array.get_u": 13,
                "array.set": 14,
                "array.fill": 16,
            }[op]
            out.append(0xFB)
            out.extend(uleb(code))
            out.extend(uleb(ty))
            return pos
        if op == "array.new_fixed":
            ty = self.resolve(self.type_ids, items[pos], "type")
            cnt = parse_u32(items[pos + 1].text)
            pos += 2
            out.append(0xFB)
            out.extend(uleb(8))
            out.extend(uleb(ty))
            out.extend(uleb(cnt))
            return pos
        if op in ("array.new_data", "array.init_data"):
            self.needs_data_count = True
            ty = self.resolve(self.type_ids, items[pos], "type")
            data = self.resolve(self.data_ids, items[pos + 1], "data")
            pos += 2
            out.append(0xFB)
            out.extend(uleb(9 if op == "array.new_data" else 18))
            out.extend(uleb(ty))
            out.extend(uleb(data))
            return pos
        if op in ("array.new_elem", "array.init_elem"):
            ty = self.resolve(self.type_ids, items[pos], "type")
            elem = self.resolve(self.elem_ids, items[pos + 1], "elem")
            pos += 2
            out.append(0xFB)
            out.extend(uleb(10 if op == "array.new_elem" else 19))
            out.extend(uleb(ty))
            out.extend(uleb(elem))
            return pos
        if op == "array.copy":
            dst = self.resolve(self.type_ids, items[pos], "type")
            src = self.resolve(self.type_ids, items[pos + 1], "type")
            pos += 2
            out.append(0xFB)
            out.extend(uleb(17))
            out.extend(uleb(dst))
            out.extend(uleb(src))
            return pos
        if op in ("ref.test", "ref.cast"):
            nullable, ht = self.enc_reftype_parts(items[pos])
            pos += 1
            base = 20 if op == "ref.test" else 22
            out.append(0xFB)
            out.extend(uleb(base + (1 if nullable else 0)))
            out.extend(ht)
            return pos
        if op in ("br_on_cast", "br_on_cast_fail"):
            lbl_idx = self.resolve_label(labels, items[pos])
            n1, ht1 = self.enc_reftype_parts(items[pos + 1])
            n2, ht2 = self.enc_reftype_parts(items[pos + 2])
            pos += 3
            flags = (1 if n1 else 0) | (2 if n2 else 0)
            out.append(0xFB)
            out.extend(uleb(24 if op == "br_on_cast" else 25))
            out.append(flags)
            out.extend(uleb(lbl_idx))
            out.extend(ht1)
            out.extend(ht2)
            return pos

        raise ParseError(f"unsupported instruction: {op}")

    def compile(self, fields: list[Any]) -> bytes:
        # Pass 1: Collect type IDs and all section-level identifiers in binary order
        # (imports first, then local definitions).
        raw_types: list[tuple[bool, list[Any]]] = []
        raw_imports: list[Any] = []
        raw_funcs: list[Any] = []
        raw_tables: list[Any] = []
        raw_mems: list[Any] = []
        raw_globals: list[Any] = []
        raw_tags: list[Any] = []
        raw_exports: list[Any] = []
        raw_starts: list[Any] = []
        raw_elems: list[Any] = []
        raw_datas: list[Any] = []

        # Helper to detect inline import inside func/table/memory/global/tag
        def extract_inline_import(item: list[Any]) -> tuple[StrLit, StrLit] | None:
            for sub in item[1:]:
                if is_list(sub, "import") and len(sub) == 3:
                    return sub[1], sub[2]
            return None

        # Pre-pass: register type IDs in order
        for f in fields:
            if is_list(f, "type"):
                if len(f) >= 2 and is_id(f[1]):
                    self.type_ids[f[1].text] = self.type_count
                self.type_count += 1
                raw_types.append((False, [f]))
            elif is_list(f, "rec"):
                group = []
                for sub in f[1:]:
                    if not is_list(sub, "type"):
                        raise ParseError(f"expected type in rec: {sub!r}")
                    if len(sub) >= 2 and is_id(sub[1]):
                        self.type_ids[sub[1].text] = self.type_count
                    self.type_count += 1
                    group.append(sub)
                raw_types.append((True, group))

        # Encode explicit types (must happen before implicit type interning)
        cur_type_idx = 0
        for is_rec, group in raw_types:
            rg = RecGroup(explicit_rec=is_rec)
            for tdef in group:
                pos = 2 if (len(tdef) >= 2 and is_id(tdef[1])) else 1
                rg.subtypes.append(self.enc_subtype(tdef[pos], cur_type_idx, is_rec))
                cur_type_idx += 1
            self.rec_groups.append(rg)

        # Separate imports vs local defs to assign exact indices
        # Track elem and data segment declaration order (inline + explicit)
        ordered_elems: list[tuple[str, int, Any]] = []
        ordered_datas: list[tuple[str, int, Any]] = []
        table_cursor = 0
        mem_cursor = 0
        for f in fields:
            if not isinstance(f, list) or not f or not isinstance(f[0], Atom):
                raise ParseError(f"invalid module field: {f!r}")
            head = f[0].text
            if head in ("type", "rec"):
                continue
            elif head == "import":
                raw_imports.append(f)
            elif head == "func":
                if extract_inline_import(f) is not None:
                    raw_imports.append(f)
                else:
                    raw_funcs.append(f)
            elif head == "table":
                if extract_inline_import(f) is not None:
                    raw_imports.append(f)
                else:
                    raw_tables.append(f)
                    # Check if this table has an inline `(elem ...)`
                    p = 2 if len(f) >= 2 and is_id(f[1]) else 1
                    while p < len(f) and is_list(f[p], "export"):
                        p += 1
                    if p < len(f) and (is_atom(f[p], "i64") or is_atom(f[p], "i32")):
                        p += 1
                    if p + 1 < len(f) and is_list(f[p + 1], "elem"):
                        ordered_elems.append(("inline", table_cursor, None))
                    table_cursor += 1
            elif head == "memory":
                if extract_inline_import(f) is not None:
                    raw_imports.append(f)
                else:
                    raw_mems.append(f)
                    # Check if this memory has an inline `(data ...)`
                    p = 2 if len(f) >= 2 and is_id(f[1]) else 1
                    while p < len(f) and is_list(f[p], "export"):
                        p += 1
                    if p < len(f) and (is_atom(f[p], "i64") or is_atom(f[p], "i32")):
                        p += 1
                    if p < len(f) and is_list(f[p], "data"):
                        ordered_datas.append(("inline", mem_cursor, None))
                    mem_cursor += 1
            elif head == "global":
                if extract_inline_import(f) is not None:
                    raw_imports.append(f)
                else:
                    raw_globals.append(f)
            elif head == "tag":
                if extract_inline_import(f) is not None:
                    raw_imports.append(f)
                else:
                    raw_tags.append(f)
            elif head == "export":
                raw_exports.append(f)
            elif head == "start":
                raw_starts.append(f)
            elif head == "elem":
                ordered_elems.append(("explicit", len(raw_elems), f))
                raw_elems.append(f)
            elif head == "data":
                ordered_datas.append(("explicit", len(raw_datas), f))
                raw_datas.append(f)
            else:
                raise ParseError(f"unknown module field: {head}")

        # Assign import IDs first
        for imp in raw_imports:
            if is_list(imp, "import"):
                desc = imp[3]
                kind = desc[0].text
                name_id = desc[1].text if len(desc) >= 2 and is_id(desc[1]) else None
            else:
                kind = imp[0].text
                name_id = imp[1].text if len(imp) >= 2 and is_id(imp[1]) else None
            if kind == "func":
                if name_id:
                    self.func_ids[name_id] = self.imported_funcs
                self.imported_funcs += 1
            elif kind == "table":
                if name_id:
                    self.table_ids[name_id] = self.imported_tables
                self.imported_tables += 1
            elif kind == "memory":
                if name_id:
                    self.mem_ids[name_id] = self.imported_mems
                self.imported_mems += 1
            elif kind == "global":
                if name_id:
                    self.global_ids[name_id] = self.imported_globals
                self.imported_globals += 1
            elif kind == "tag":
                if name_id:
                    self.tag_ids[name_id] = self.imported_tags
                self.imported_tags += 1

        # Assign local IDs
        for idx, fn in enumerate(raw_funcs):
            if len(fn) >= 2 and is_id(fn[1]):
                self.func_ids[fn[1].text] = self.imported_funcs + idx
        for idx, tb in enumerate(raw_tables):
            if len(tb) >= 2 and is_id(tb[1]):
                self.table_ids[tb[1].text] = self.imported_tables + idx
        for idx, mm in enumerate(raw_mems):
            if len(mm) >= 2 and is_id(mm[1]):
                self.mem_ids[mm[1].text] = self.imported_mems + idx
        for idx, gl in enumerate(raw_globals):
            if len(gl) >= 2 and is_id(gl[1]):
                self.global_ids[gl[1].text] = self.imported_globals + idx
        for idx, tg in enumerate(raw_tags):
            if len(tg) >= 2 and is_id(tg[1]):
                self.tag_ids[tg[1].text] = self.imported_tags + idx
        for seg_idx, (kind, _, node) in enumerate(ordered_elems):
            if kind == "explicit" and len(node) >= 2 and is_id(node[1]):
                self.elem_ids[node[1].text] = seg_idx
        for seg_idx, (kind, _, node) in enumerate(ordered_datas):
            if kind == "explicit" and len(node) >= 2 and is_id(node[1]):
                self.data_ids[node[1].text] = seg_idx

        # Encode imports
        fi = ti = mi = gi = tgi = 0
        for imp in raw_imports:
            if is_list(imp, "import"):
                mod_name = imp[1].raw
                fld_name = imp[2].raw
                desc = imp[3]
                kind = desc[0].text
                dpos = 2 if len(desc) >= 2 and is_id(desc[1]) else 1
                inline_exports: list[bytes] = []
                desc_items = desc[dpos:]
            else:
                kind = imp[0].text
                pos = 2 if len(imp) >= 2 and is_id(imp[1]) else 1
                inline_exports = []
                mod_name = b""
                fld_name = b""
                while pos < len(imp):
                    if is_list(imp[pos], "export"):
                        inline_exports.append(imp[pos][1].raw)
                        pos += 1
                    elif is_list(imp[pos], "import"):
                        mod_name = imp[pos][1].raw
                        fld_name = imp[pos][2].raw
                        pos += 1
                        break
                    else:
                        break
                desc_items = imp[pos:]

            if kind == "func":
                ty_idx, _, _ = self.parse_typeuse(desc_items, 0)
                self.imports.append(enc_str(mod_name) + enc_str(fld_name) + bytes([0x00]) + uleb(ty_idx))
                for ex in inline_exports:
                    self.exports.append(enc_str(ex) + bytes([0x00]) + uleb(fi))
                fi += 1
            elif kind == "table":
                lim, p, _ = self.parse_limits(desc_items, 0)
                reftype = self.enc_valtype(desc_items[p])
                self.imports.append(enc_str(mod_name) + enc_str(fld_name) + bytes([0x01]) + reftype + lim)
                for ex in inline_exports:
                    self.exports.append(enc_str(ex) + bytes([0x01]) + uleb(ti))
                ti += 1
            elif kind == "memory":
                lim, _, _ = self.parse_limits(desc_items, 0, allow_shared=True)
                self.imports.append(enc_str(mod_name) + enc_str(fld_name) + bytes([0x02]) + lim)
                for ex in inline_exports:
                    self.exports.append(enc_str(ex) + bytes([0x02]) + uleb(mi))
                mi += 1
            elif kind == "global":
                gt = self._enc_globaltype(desc_items[0])
                self.imports.append(enc_str(mod_name) + enc_str(fld_name) + bytes([0x03]) + gt)
                for ex in inline_exports:
                    self.exports.append(enc_str(ex) + bytes([0x03]) + uleb(gi))
                gi += 1
            elif kind == "tag":
                ty_idx, _, _ = self.parse_typeuse(desc_items, 0)
                self.imports.append(enc_str(mod_name) + enc_str(fld_name) + bytes([0x04, 0x00]) + uleb(ty_idx))
                for ex in inline_exports:
                    self.exports.append(enc_str(ex) + bytes([0x04]) + uleb(tgi))
                tgi += 1

        # First pass over local functions: intern typeuses & register inline exports
        parsed_funcs: list[tuple[int, dict[str, int], list[Any]]] = []
        for idx, fn in enumerate(raw_funcs):
            fidx = self.imported_funcs + idx
            pos = 2 if len(fn) >= 2 and is_id(fn[1]) else 1
            while pos < len(fn) and is_list(fn[pos], "export"):
                self.exports.append(enc_str(fn[pos][1].raw) + bytes([0x00]) + uleb(fidx))
                pos += 1
            ty_idx, pnames, pos = self.parse_typeuse(fn, pos)
            self.func_types.append(ty_idx)
            parsed_funcs.append((ty_idx, pnames, fn[pos:]))

        # Encode local tables (may produce synthetic active elems)
        inline_elems: list[bytes] = []
        for idx, tb in enumerate(raw_tables):
            tidx = self.imported_tables + idx
            pos = 2 if len(tb) >= 2 and is_id(tb[1]) else 1
            while pos < len(tb) and is_list(tb[pos], "export"):
                self.exports.append(enc_str(tb[pos][1].raw) + bytes([0x01]) + uleb(tidx))
                pos += 1
            # Check for inline elem abbreviation: (table i64? reftype (elem ...))
            is_64_inline = False
            save_pos = pos
            if pos < len(tb) and is_atom(tb[pos], "i64"):
                is_64_inline = True
                pos += 1
            elif pos < len(tb) and is_atom(tb[pos], "i32"):
                pos += 1
            if pos + 1 < len(tb) and is_list(tb[pos + 1], "elem"):
                reftype_node = tb[pos]
                reftype = self.enc_valtype(reftype_node)
                elem_node = tb[pos + 1]
                items = elem_node[1:]
                count = len(items)
                flags = 0x01 | (0x04 if is_64_inline else 0x00)
                lim = bytes([flags]) + uleb(count) + uleb(count)
                self.tables.append(reftype + lim)
                offset_expr = (bytes([0x42, 0x00, 0x0B]) if is_64_inline else bytes([0x41, 0x00, 0x0B]))
                inline_elems.append(
                    self._enc_elem_items(tidx, offset_expr, reftype_node, items, active=True)
                )
            else:
                pos = save_pos
                lim, pos, _ = self.parse_limits(tb, pos)
                reftype = self.enc_valtype(tb[pos])
                pos += 1
                if pos < len(tb):
                    # Wasm 3.0 table init expr: 0x40 0x00 tabletype expr
                    init_expr = self.compile_expr(tb[pos:], {}, [])
                    self.tables.append(bytes([0x40, 0x00]) + reftype + lim + init_expr)
                else:
                    self.tables.append(reftype + lim)

        # Encode local memories (may produce synthetic active datas)
        inline_datas: list[bytes] = []
        for idx, mm in enumerate(raw_mems):
            midx = self.imported_mems + idx
            pos = 2 if len(mm) >= 2 and is_id(mm[1]) else 1
            while pos < len(mm) and is_list(mm[pos], "export"):
                self.exports.append(enc_str(mm[pos][1].raw) + bytes([0x02]) + uleb(midx))
                pos += 1
            is_64_inline = False
            save_pos = pos
            if pos < len(mm) and is_atom(mm[pos], "i64"):
                is_64_inline = True
                pos += 1
            elif pos < len(mm) and is_atom(mm[pos], "i32"):
                pos += 1
            if pos < len(mm) and is_list(mm[pos], "data"):
                raw_bytes = b"".join(s.raw for s in mm[pos][1:] if isinstance(s, StrLit))
                pages = (len(raw_bytes) + 65535) // 65536
                flags = 0x01 | (0x04 if is_64_inline else 0x00)
                lim = bytes([flags]) + uleb(pages) + uleb(pages)
                self.memories.append(lim)
                offset_expr = (bytes([0x42, 0x00, 0x0B]) if is_64_inline else bytes([0x41, 0x00, 0x0B]))
                if midx == 0:
                    inline_datas.append(bytes([0x00]) + offset_expr + enc_str(raw_bytes))
                else:
                    inline_datas.append(bytes([0x02]) + uleb(midx) + offset_expr + enc_str(raw_bytes))
            else:
                pos = save_pos
                lim, _, _ = self.parse_limits(mm, pos, allow_shared=True)
                self.memories.append(lim)

        # Encode local tags
        for idx, tg in enumerate(raw_tags):
            tgidx = self.imported_tags + idx
            pos = 2 if len(tg) >= 2 and is_id(tg[1]) else 1
            while pos < len(tg) and is_list(tg[pos], "export"):
                self.exports.append(enc_str(tg[pos][1].raw) + bytes([0x04]) + uleb(tgidx))
                pos += 1
            ty_idx, _, _ = self.parse_typeuse(tg, pos)
            self.tags.append(bytes([0x00]) + uleb(ty_idx))

        # Encode local globals
        for idx, gl in enumerate(raw_globals):
            gidx = self.imported_globals + idx
            pos = 2 if len(gl) >= 2 and is_id(gl[1]) else 1
            while pos < len(gl) and is_list(gl[pos], "export"):
                self.exports.append(enc_str(gl[pos][1].raw) + bytes([0x03]) + uleb(gidx))
                pos += 1
            gt = self._enc_globaltype(gl[pos])
            expr = self.compile_expr(gl[pos + 1 :], {}, [])
            self.globals.append(gt + expr)

        # Encode explicit exports
        for ex in raw_exports:
            ex_name = ex[1].raw
            desc = ex[2]
            kind = desc[0].text
            if kind == "func":
                self.exports.append(enc_str(ex_name) + bytes([0x00]) + uleb(self.resolve(self.func_ids, desc[1], "func")))
            elif kind == "table":
                self.exports.append(enc_str(ex_name) + bytes([0x01]) + uleb(self.resolve(self.table_ids, desc[1], "table")))
            elif kind == "memory":
                self.exports.append(enc_str(ex_name) + bytes([0x02]) + uleb(self.resolve(self.mem_ids, desc[1], "memory")))
            elif kind == "global":
                self.exports.append(enc_str(ex_name) + bytes([0x03]) + uleb(self.resolve(self.global_ids, desc[1], "global")))
            elif kind == "tag":
                self.exports.append(enc_str(ex_name) + bytes([0x04]) + uleb(self.resolve(self.tag_ids, desc[1], "tag")))
            else:
                raise ParseError(f"unknown export kind: {kind}")

        # Start
        if raw_starts:
            self.start = self.resolve(self.func_ids, raw_starts[0][1], "func")

        # Elements (emit in exact declaration order matching elem_ids)
        inline_elem_iter = iter(inline_elems)
        for kind, _, node in ordered_elems:
            if kind == "inline":
                self.elems.append(next(inline_elem_iter))
            else:
                self.elems.append(self._enc_elem(node))

        # Datas (emit in exact declaration order matching data_ids)
        inline_data_iter = iter(inline_datas)
        for kind, _, node in ordered_datas:
            if kind == "inline":
                self.datas.append(next(inline_data_iter))
            else:
                self.datas.append(self._enc_data(node))

        # Compile function bodies
        for ty_idx, pnames, body_items in parsed_funcs:
            sig = self.type_sigs.get(ty_idx)
            num_params = 0
            if sig is not None:
                # Count params from type signature
                num_params = self._count_valtypes(sig[0])
            local_ids = dict(pnames)
            local_types: list[bytes] = []
            pos = 0
            while pos < len(body_items) and is_list(body_items[pos], "local"):
                loc = body_items[pos]
                if len(loc) >= 2 and is_id(loc[1]):
                    local_ids[loc[1].text] = num_params + len(local_types)
                    local_types.append(self.enc_valtype(loc[2]))
                else:
                    for sub in loc[1:]:
                        local_types.append(self.enc_valtype(sub))
                pos += 1
            # Run-length encode locals
            local_groups: list[bytes] = []
            for lt in local_types:
                if local_groups and local_groups[-1][1] == lt:
                    local_groups[-1] = (local_groups[-1][0] + 1, lt)
                else:
                    local_groups.append((1, lt))
            loc_bytes = enc_vec([uleb(c) + lt for c, lt in local_groups])
            code = self.compile_expr(body_items[pos:], local_ids, [])
            body_raw = loc_bytes + code
            self.func_bodies.append(uleb(len(body_raw)) + body_raw)

        # Assemble binary
        out = bytearray(b"\x00asm\x01\x00\x00\x00")
        if self.rec_groups:
            type_entries: list[bytes] = []
            for rg in self.rec_groups:
                if rg.explicit_rec:
                    type_entries.append(bytes([0x4E]) + enc_vec(rg.subtypes))
                else:
                    type_entries.extend(rg.subtypes)
            out.extend(enc_section(1, enc_vec(type_entries)))
        if self.imports:
            out.extend(enc_section(2, enc_vec(self.imports)))
        if self.func_types:
            out.extend(enc_section(3, enc_vec([uleb(x) for x in self.func_types])))
        if self.tables:
            out.extend(enc_section(4, enc_vec(self.tables)))
        if self.memories:
            out.extend(enc_section(5, enc_vec(self.memories)))
        if self.tags:
            out.extend(enc_section(13, enc_vec(self.tags)))
        if self.globals:
            out.extend(enc_section(6, enc_vec(self.globals)))
        if self.exports:
            out.extend(enc_section(7, enc_vec(self.exports)))
        if self.start is not None:
            out.extend(enc_section(8, uleb(self.start)))
        if self.elems:
            out.extend(enc_section(9, enc_vec(self.elems)))
        if self.needs_data_count:
            out.extend(enc_section(12, uleb(len(self.datas))))
        if self.func_bodies:
            out.extend(enc_section(10, enc_vec(self.func_bodies)))
        if self.datas:
            out.extend(enc_section(11, enc_vec(self.datas)))
        return bytes(out)

    def _count_valtypes(self, encoded: bytes) -> int:
        i = 0
        count = 0
        n = len(encoded)
        while i < n:
            b = encoded[i]
            i += 1
            if b in (0x63, 0x64):
                # skip sleb heap type
                while i < n and (encoded[i] & 0x80):
                    i += 1
                i += 1
            count += 1
        return count

    def _enc_globaltype(self, node: Any) -> bytes:
        if is_list(node, "mut") and len(node) == 2:
            return self.enc_valtype(node[1]) + bytes([1])
        return self.enc_valtype(node) + bytes([0])

    def _enc_elem_items(
        self,
        table_idx: int,
        offset_expr: bytes | None,
        reftype_node: Any,
        items: list[Any],
        active: bool,
        declarative: bool = False,
    ) -> bytes:
        # Determine if all items are plain func indices (or `(func ...)`?) vs expressions
        all_func_indices = (
            is_atom(reftype_node, "funcref")
            and all(isinstance(x, Atom) for x in items)
        )
        if all_func_indices:
            indices = [uleb(self.resolve(self.func_ids, x, "func")) for x in items]
            if active:
                if table_idx == 0:
                    return bytes([0x00]) + offset_expr + enc_vec(indices)
                return bytes([0x02]) + uleb(table_idx) + offset_expr + bytes([0x00]) + enc_vec(indices)
            elif declarative:
                return bytes([0x03, 0x00]) + enc_vec(indices)
            else:
                return bytes([0x01, 0x00]) + enc_vec(indices)

        # Expression items
        exprs: list[bytes] = []
        for it in items:
            if is_list(it, "item"):
                exprs.append(self.compile_expr(it[1:], {}, []))
            elif isinstance(it, list):
                exprs.append(self.compile_expr([it], {}, []))
            else:
                # Bare func index inside typed elem list
                fn = self.resolve(self.func_ids, it, "func")
                exprs.append(bytes([0xD2]) + uleb(fn) + bytes([0x0B]))
        rt = self.enc_valtype(reftype_node)
        if active:
            if table_idx == 0 and is_atom(reftype_node, "funcref"):
                return bytes([0x04]) + offset_expr + enc_vec(exprs)
            return bytes([0x06]) + uleb(table_idx) + offset_expr + rt + enc_vec(exprs)
        elif declarative:
            return bytes([0x07]) + rt + enc_vec(exprs)
        else:
            return bytes([0x05]) + rt + enc_vec(exprs)

    def _enc_elem(self, el: list[Any]) -> bytes:
        pos = 2 if len(el) >= 2 and is_id(el[1]) else 1
        active = False
        declarative = False
        table_idx = 0
        offset_expr: bytes | None = None

        if pos < len(el) and is_atom(el[pos], "declare"):
            declarative = True
            pos += 1
        else:
            if pos < len(el) and is_list(el[pos], "table"):
                active = True
                table_idx = self.resolve(self.table_ids, el[pos][1], "table")
                pos += 1
            if pos < len(el) and is_list(el[pos], "offset"):
                active = True
                offset_expr = self.compile_expr(el[pos][1:], {}, [])
                pos += 1
            elif (
                pos < len(el)
                and isinstance(el[pos], list)
                and el[pos]
                and is_atom(el[pos][0])
                and el[pos][0].text not in ("ref", "item")
            ):
                active = True
                offset_expr = self.compile_expr([el[pos]], {}, [])
                pos += 1

        # Determine element type & items
        reftype_node: Any = Atom("funcref")
        if pos < len(el):
            cur = el[pos]
            if is_atom(cur, "func"):
                pos += 1
                return self._enc_elem_items(
                    table_idx, offset_expr, Atom("funcref"), el[pos:], active, declarative
                )
            if (isinstance(cur, Atom) and cur.text in SHORTHAND_REF_TYPES) or is_list(cur, "ref"):
                reftype_node = cur
                pos += 1
        return self._enc_elem_items(
            table_idx, offset_expr, reftype_node, el[pos:], active, declarative
        )

    def _enc_data(self, dt: list[Any]) -> bytes:
        pos = 2 if len(dt) >= 2 and is_id(dt[1]) else 1
        active = False
        mem_idx = 0
        offset_expr: bytes | None = None
        if pos < len(dt) and is_list(dt[pos], "memory"):
            active = True
            mem_idx = self.resolve(self.mem_ids, dt[pos][1], "memory")
            pos += 1
        if pos < len(dt) and is_list(dt[pos], "offset"):
            active = True
            offset_expr = self.compile_expr(dt[pos][1:], {}, [])
            pos += 1
        elif pos < len(dt) and isinstance(dt[pos], list):
            active = True
            offset_expr = self.compile_expr([dt[pos]], {}, [])
            pos += 1
        raw = b"".join(s.raw for s in dt[pos:] if isinstance(s, StrLit))
        if not active:
            return bytes([0x01]) + enc_str(raw)
        assert offset_expr is not None
        if mem_idx == 0:
            return bytes([0x00]) + offset_expr + enc_str(raw)
        return bytes([0x02]) + uleb(mem_idx) + offset_expr + enc_str(raw)


def compile_module_sexpr(expr: list[Any]) -> tuple[str | None, bytes, bool, bool]:
    """Compile `(module ...)`.
    Returns `(name, wasm_bytes, is_definition, is_binary_literal)`.
    """
    pos = 1
    is_def = False
    if pos < len(expr) and is_atom(expr[pos], "definition"):
        is_def = True
        pos += 1
    name: str | None = None
    if pos < len(expr) and is_id(expr[pos]):
        name = expr[pos].text
        pos += 1
    if pos < len(expr) and is_atom(expr[pos], "binary"):
        raw = b"".join(s.raw for s in expr[pos + 1 :] if isinstance(s, StrLit))
        return name, raw, is_def, True
    if pos < len(expr) and is_atom(expr[pos], "quote"):
        raw = b"".join(s.raw for s in expr[pos + 1 :] if isinstance(s, StrLit))
        text = raw.decode("utf-8")
        sub_exprs = parse_sexprs(text)
        if len(sub_exprs) == 1 and is_list(sub_exprs[0], "module"):
            _, wasm, _, is_bin = compile_module_sexpr(sub_exprs[0])
            return name, wasm, is_def, is_bin
        wasm = ModuleCompiler().compile(sub_exprs)
        return name, wasm, is_def, False
    wasm = ModuleCompiler().compile(expr[pos:])
    return name, wasm, is_def, False


# ---------------------------------------------------------------------------
# WAST script command compiler & binary serializer
# ---------------------------------------------------------------------------

# Value tags in spec_core_cases.bin
VAL_I32 = 1
VAL_I64 = 2
VAL_F32 = 3
VAL_F64 = 4
VAL_V128 = 5
VAL_REF_NULL = 6
VAL_REF_EXTERN = 7
VAL_REF_FUNC = 8
VAL_REF_ANY = 9
VAL_REF_EQ = 10
VAL_REF_I31 = 11
VAL_REF_STRUCT = 12
VAL_REF_ARRAY = 13
VAL_REF_EXN = 14
VAL_F32_CANON_NAN = 15
VAL_F32_ARITH_NAN = 16
VAL_F64_CANON_NAN = 17
VAL_F64_ARITH_NAN = 18
VAL_V128_F32_NAN = 19  # 4 lanes: tag (0=exact u32, 1=canon nan, 2=arith nan)
VAL_V128_F64_NAN = 20  # 2 lanes: tag (0=exact u64, 1=canon nan, 2=arith nan)
VAL_EITHER = 21  # count + alternatives
VAL_REF_HOST = 22  # ref.host N

# Command tags
CMD_MODULE = 1
CMD_MODULE_DEF = 2
CMD_MODULE_INSTANCE = 3
CMD_REGISTER = 4
CMD_INVOKE = 5
CMD_ASSERT_RETURN = 6
CMD_ASSERT_TRAP_ACTION = 7
CMD_ASSERT_TRAP_MODULE = 8
CMD_ASSERT_EXCEPTION = 9
CMD_ASSERT_EXHAUSTION = 10
CMD_ASSERT_INVALID = 11
CMD_ASSERT_MALFORMED = 12
CMD_ASSERT_UNLINKABLE = 13

# Action tags
ACT_INVOKE = 1
ACT_GET = 2


def pack_str(s: str) -> bytes:
    b = s.encode("utf-8")
    return struct.pack("<I", len(b)) + b


def pack_opt_str(s: str | None) -> bytes:
    if s is None:
        return b"\x00"
    return b"\x01" + pack_str(s)


def pack_bytes(b: bytes) -> bytes:
    return struct.pack("<I", len(b)) + b


def encode_const_value(expr: Any, allow_expected: bool = False) -> bytes:
    if not isinstance(expr, list) or not expr or not isinstance(expr[0], Atom):
        raise ParseError(f"invalid value expr: {expr!r}")
    op = expr[0].text
    if op == "either" and allow_expected:
        alts = [encode_const_value(sub, allow_expected=True) for sub in expr[1:]]
        return bytes([VAL_EITHER]) + struct.pack("<I", len(alts)) + b"".join(alts)
    if op == "i32.const":
        v = parse_int(expr[1].text, 32) & 0xFFFFFFFF
        return bytes([VAL_I32]) + struct.pack("<I", v)
    if op == "i64.const":
        v = parse_int(expr[1].text, 64) & 0xFFFFFFFFFFFFFFFF
        return bytes([VAL_I64]) + struct.pack("<Q", v)
    if op == "f32.const":
        t = expr[1].text
        if allow_expected and t == "nan:canonical":
            return bytes([VAL_F32_CANON_NAN])
        if allow_expected and t == "nan:arithmetic":
            return bytes([VAL_F32_ARITH_NAN])
        bits = parse_float_bits(t, 32)
        return bytes([VAL_F32]) + struct.pack("<I", bits)
    if op == "f64.const":
        t = expr[1].text
        if allow_expected and t == "nan:canonical":
            return bytes([VAL_F64_CANON_NAN])
        if allow_expected and t == "nan:arithmetic":
            return bytes([VAL_F64_ARITH_NAN])
        bits = parse_float_bits(t, 64)
        return bytes([VAL_F64]) + struct.pack("<Q", bits)
    if op == "v128.const":
        shape = expr[1].text
        if allow_expected and shape == "f32x4" and any(
            isinstance(x, Atom) and x.text in ("nan:canonical", "nan:arithmetic")
            for x in expr[2:6]
        ):
            out = bytearray([VAL_V128_F32_NAN])
            for x in expr[2:6]:
                if x.text == "nan:canonical":
                    out.append(1)
                elif x.text == "nan:arithmetic":
                    out.append(2)
                else:
                    out.append(0)
                    out.extend(struct.pack("<I", parse_float_bits(x.text, 32)))
            return bytes(out)
        if allow_expected and shape == "f64x2" and any(
            isinstance(x, Atom) and x.text in ("nan:canonical", "nan:arithmetic")
            for x in expr[2:4]
        ):
            out = bytearray([VAL_V128_F64_NAN])
            for x in expr[2:4]:
                if x.text == "nan:canonical":
                    out.append(1)
                elif x.text == "nan:arithmetic":
                    out.append(2)
                else:
                    out.append(0)
                    out.extend(struct.pack("<Q", parse_float_bits(x.text, 64)))
            return bytes(out)
        mc = ModuleCompiler()
        raw16, _ = mc.parse_v128_const(expr, 1)
        return bytes([VAL_V128]) + raw16
    if op == "ref.null":
        ht = expr[1].text if len(expr) > 1 and isinstance(expr[1], Atom) else "any"
        return bytes([VAL_REF_NULL]) + pack_str(ht)
    if op == "ref.extern":
        if len(expr) == 1 and allow_expected:
            return bytes([VAL_REF_EXTERN, 0])
        val = parse_u32(expr[1].text)
        return bytes([VAL_REF_EXTERN, 1]) + struct.pack("<I", val)
    if op == "ref.host":
        if len(expr) == 1 and allow_expected:
            return bytes([VAL_REF_HOST, 0])
        val = parse_u32(expr[1].text)
        return bytes([VAL_REF_HOST, 1]) + struct.pack("<I", val)
    if op == "ref.func":
        return bytes([VAL_REF_FUNC])
    if op == "ref.any":
        return bytes([VAL_REF_ANY])
    if op == "ref.eq":
        return bytes([VAL_REF_EQ])
    if op == "ref.i31":
        return bytes([VAL_REF_I31])
    if op == "ref.struct":
        return bytes([VAL_REF_STRUCT])
    if op == "ref.array":
        return bytes([VAL_REF_ARRAY])
    if op == "ref.exn":
        return bytes([VAL_REF_EXN])
    raise ParseError(f"unsupported value expr: {expr!r}")


def encode_action(expr: list[Any]) -> bytes:
    head = expr[0].text
    pos = 1
    mod_name: str | None = None
    if pos < len(expr) and is_id(expr[pos]):
        mod_name = expr[pos].text
        pos += 1
    export_name = expr[pos].raw.decode("utf-8")
    pos += 1
    if head == "invoke":
        args = [encode_const_value(a, allow_expected=False) for a in expr[pos:]]
        return (
            bytes([ACT_INVOKE])
            + pack_opt_str(mod_name)
            + pack_str(export_name)
            + struct.pack("<I", len(args))
            + b"".join(args)
        )
    if head == "get":
        return bytes([ACT_GET]) + pack_opt_str(mod_name) + pack_str(export_name)
    raise ParseError(f"unknown action: {head}")


def compile_wast_file(src: str) -> tuple[list[bytes], int]:
    """Compile one `.wast` file into encoded commands and assertion count."""
    exprs = parse_sexprs(src)
    # Handle inline-module.wast (top-level module fields without outer `(module ...)`)
    if exprs and is_list(exprs[0]) and exprs[0][0].text in (
        "type",
        "rec",
        "import",
        "func",
        "table",
        "memory",
        "global",
        "tag",
        "export",
        "start",
        "elem",
        "data",
    ):
        wasm = ModuleCompiler().compile(exprs)
        return [bytes([CMD_MODULE]) + pack_opt_str(None) + pack_bytes(wasm)], 0

    commands: list[bytes] = []
    assertions = 0
    for expr in exprs:
        if not isinstance(expr, list) or not expr or not isinstance(expr[0], Atom):
            raise ParseError(f"invalid top-level command: {expr!r}")
        cmd = expr[0].text
        if cmd == "module":
            if len(expr) >= 3 and is_atom(expr[1], "instance"):
                # (module instance $inst? $def)
                if len(expr) == 4 and is_id(expr[2]):
                    inst_name: str | None = expr[2].text
                    def_name = expr[3].text
                else:
                    inst_name = None
                    def_name = expr[2].text
                commands.append(
                    bytes([CMD_MODULE_INSTANCE]) + pack_opt_str(inst_name) + pack_str(def_name)
                )
            else:
                name, wasm, is_def, _ = compile_module_sexpr(expr)
                tag = CMD_MODULE_DEF if is_def else CMD_MODULE
                commands.append(bytes([tag]) + pack_opt_str(name) + pack_bytes(wasm))
        elif cmd == "register":
            alias = expr[1].raw.decode("utf-8")
            mod_name = expr[2].text if len(expr) > 2 and is_id(expr[2]) else None
            commands.append(bytes([CMD_REGISTER]) + pack_str(alias) + pack_opt_str(mod_name))
        elif cmd in ("invoke", "get"):
            commands.append(bytes([CMD_INVOKE]) + encode_action(expr))
        elif cmd == "assert_return":
            act = encode_action(expr[1])
            expected = [encode_const_value(e, allow_expected=True) for e in expr[2:]]
            commands.append(
                bytes([CMD_ASSERT_RETURN])
                + act
                + struct.pack("<I", len(expected))
                + b"".join(expected)
            )
            assertions += 1
        elif cmd == "assert_trap":
            msg = expr[2].raw.decode("utf-8", errors="replace")
            if is_list(expr[1], "module"):
                _, wasm, _, _ = compile_module_sexpr(expr[1])
                commands.append(bytes([CMD_ASSERT_TRAP_MODULE]) + pack_bytes(wasm) + pack_str(msg))
            else:
                act = encode_action(expr[1])
                commands.append(bytes([CMD_ASSERT_TRAP_ACTION]) + act + pack_str(msg))
            assertions += 1
        elif cmd == "assert_exception":
            act = encode_action(expr[1])
            commands.append(bytes([CMD_ASSERT_EXCEPTION]) + act)
            assertions += 1
        elif cmd == "assert_exhaustion":
            act = encode_action(expr[1])
            msg = expr[2].raw.decode("utf-8", errors="replace")
            commands.append(bytes([CMD_ASSERT_EXHAUSTION]) + act + pack_str(msg))
            assertions += 1
        elif cmd == "assert_invalid":
            msg = expr[2].raw.decode("utf-8", errors="replace")
            _, wasm, _, _ = compile_module_sexpr(expr[1])
            commands.append(bytes([CMD_ASSERT_INVALID]) + pack_bytes(wasm) + pack_str(msg))
            assertions += 1
        elif cmd == "assert_malformed":
            msg = expr[2].raw.decode("utf-8", errors="replace")
            # Only binary malformed tests exercise the binary decoder; text-format
            # `(module quote ...)` malformed tests test the WAT text parser itself.
            if len(expr[1]) >= 2 and (
                is_atom(expr[1][1], "binary")
                or (len(expr[1]) >= 3 and is_id(expr[1][1]) and is_atom(expr[1][2], "binary"))
            ):
                _, wasm, _, _ = compile_module_sexpr(expr[1])
                commands.append(
                    bytes([CMD_ASSERT_MALFORMED, 1]) + pack_bytes(wasm) + pack_str(msg)
                )
                assertions += 1
        elif cmd == "assert_unlinkable":
            msg = expr[2].raw.decode("utf-8", errors="replace")
            _, wasm, _, _ = compile_module_sexpr(expr[1])
            commands.append(bytes([CMD_ASSERT_UNLINKABLE]) + pack_bytes(wasm) + pack_str(msg))
            assertions += 1
        else:
            raise ParseError(f"unsupported top-level command: {cmd}")
    return commands, assertions


# ---------------------------------------------------------------------------
# Import driver & manifest checker
# ---------------------------------------------------------------------------


def generate(vendor: Path) -> tuple[bytes, str, bytes]:
    core_dir = vendor / "test/core"
    license_bytes = (
        f"# WebAssembly Specification Core Testsuite License\n\n"
        f"Derived from `{REPOSITORY}` at revision `{REVISION}` (`test/core/`).\n\n"
    ).encode("utf-8") + (vendor / "test/LICENSE").read_bytes()

    sources = []
    skipped = []
    file_blobs: list[bytes] = []
    total_commands = 0
    total_assertions = 0

    for path in sorted(core_dir.rglob("*.wast")):
        rel = path.relative_to(core_dir).as_posix()
        if rel in TEXT_ONLY_FILES:
            skipped.append({"path": rel, "reason": TEXT_ONLY_FILES[rel]})
            continue
        raw = path.read_bytes()
        try:
            text = raw.decode("utf-8")
            cmds, assertions = compile_wast_file(text)
        except Exception as exc:
            skipped.append({"path": rel, "reason": f"compiler skipped: {exc}"})
            continue
        if not cmds:
            skipped.append({"path": rel, "reason": "text-only assertions (no binary commands)"})
            continue
        blob = pack_str(rel) + struct.pack("<I", len(cmds)) + b"".join(cmds)
        file_blobs.append(blob)
        total_commands += len(cmds)
        total_assertions += assertions
        sources.append(
            {
                "path": f"test/core/{rel}",
                "sha256": hashlib.sha256(raw).hexdigest(),
                "commands": len(cmds),
                "assertions": assertions,
            }
        )

    fixture_bytes = MAGIC + struct.pack("<I", len(file_blobs)) + b"".join(file_blobs)
    manifest = {
        "upstream_repository": REPOSITORY,
        "upstream_revision": REVISION,
        "license": "Apache-2.0 (WebAssembly/spec); see WASM-SPEC-LICENSE.md in this directory",
        "fixture_file": "spec_core_cases.bin",
        "fixture_sha256": hashlib.sha256(fixture_bytes).hexdigest(),
        "license_file": "WASM-SPEC-LICENSE.md",
        "license_sha256": hashlib.sha256(license_bytes).hexdigest(),
        "file_count": len(sources),
        "command_count": total_commands,
        "assertion_count": total_assertions,
        "skipped_files": skipped,
        "sources": sources,
    }
    return fixture_bytes, json.dumps(manifest, indent=2) + "\n", license_bytes


def check(
    fixture_path: Path = FIXTURE,
    manifest_path: Path = MANIFEST,
    license_path: Path = LICENSE_OUT,
) -> None:
    manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    if manifest["upstream_revision"] != REVISION:
        raise ValueError(
            f"manifest revision {manifest['upstream_revision']} differs from pinned {REVISION}"
        )
    if not license_path.is_file():
        raise ValueError(f"missing upstream license file: {license_path}")
    if hashlib.sha256(license_path.read_bytes()).hexdigest() != manifest["license_sha256"]:
        raise ValueError("WASM-SPEC-LICENSE.md digest differs from manifest")
    raw = fixture_path.read_bytes()
    if hashlib.sha256(raw).hexdigest() != manifest["fixture_sha256"]:
        raise ValueError("spec_core_cases.bin differs from manifest; regenerate with --vendor")
    if not raw.startswith(MAGIC):
        raise ValueError("spec_core_cases.bin has invalid header magic")
    file_count = struct.unpack_from("<I", raw, len(MAGIC))[0]
    if file_count != manifest["file_count"] or file_count != len(manifest["sources"]):
        raise ValueError("file count mismatch between binary bundle and manifest")
    if sum(s["commands"] for s in manifest["sources"]) != manifest["command_count"]:
        raise ValueError("aggregate command count mismatch in manifest")
    if sum(s["assertions"] for s in manifest["sources"]) != manifest["assertion_count"]:
        raise ValueError("aggregate assertion count mismatch in manifest")


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    group = parser.add_mutually_exclusive_group(required=True)
    group.add_argument("--vendor", type=Path, help=f"checkout of {REPOSITORY} at {REVISION}")
    group.add_argument("--check", action="store_true", help="verify vendored digests")
    options = parser.parse_args(argv)

    if options.check:
        check()
        return 0

    head = subprocess.run(
        ["git", "-C", str(options.vendor), "rev-parse", "HEAD"],
        check=True,
        capture_output=True,
        text=True,
    ).stdout.strip()
    if head != REVISION:
        print(f"checkout is at {head}, expected {REVISION}", file=sys.stderr)
        return 1

    fixture_bytes, manifest_json, license_bytes = generate(options.vendor)
    DESTINATION.mkdir(parents=True, exist_ok=True)
    FIXTURE.write_bytes(fixture_bytes)
    MANIFEST.write_text(manifest_json, encoding="utf-8")
    LICENSE_OUT.write_bytes(license_bytes)
    data = json.loads(manifest_json)
    print(
        f"imported {data['file_count']} files "
        f"({data['command_count']} commands, {data['assertion_count']} assertions, "
        f"{len(data['skipped_files'])} skipped, {len(fixture_bytes)} bytes)"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
