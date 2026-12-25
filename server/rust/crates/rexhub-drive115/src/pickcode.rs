//! High-fidelity port of `p115pickcode` (0.0.5).
//!
//! IDs are arbitrary-precision integers (`num_bigint::BigInt`) and pickcodes are
//! strings over `0-9a-z`, matching Python slicing and base-36 rules.

use num_bigint::{BigInt, Sign};
use num_traits::{Signed, ToPrimitive, Zero};
use thiserror::Error;

pub const ALPHABET: &str = "0123456789abcdefghijklmnopqrstuvwxyz";
pub const DEFAULT_STABLE_POINT: &str = "0000";
pub const DEFAULT_PREFIX: &str = "a";

const ALPHABET_CHARS: [char; 36] = [
    '0', '1', '2', '3', '4', '5', '6', '7', '8', '9', 'a', 'b', 'c', 'd', 'e', 'f', 'g', 'h', 'i',
    'j', 'k', 'l', 'm', 'n', 'o', 'p', 'q', 'r', 's', 't', 'u', 'v', 'w', 'x', 'y', 'z',
];

// `src` strings passed to Python `str.maketrans(src, ALPHABET)` in p115pickcode.
const PREFIX_SOURCES: [(&str, &str); 10] = [
    ("a", "fuln1ytpj3smg8d5a094qh7cxkbi62zvewro"),
    ("b", "sk721n9a0emlfpcrzbqdw3gjh6ty5xui48vo"),
    ("c", "ywcz3hite6f1j0guoakvdb2ns7p8qr9ml5x4"),
    ("d", "rq2vl5o7wsken9u8tp4jg3zbyc6xmhifd01a"),
    ("e", "ljm9eqbcfhw7ktv3x1dgp5ua8y6s4znr2io0"),
    ("fa", "fumk0ytpj3sng8d5a194qh7cxlbi62zvewro"),
    ("fb", "sk732o9a1enmfpcrzbqdw4gjh6ty5xui08vl"),
    ("fc", "ywcz6hite9f4j3gup2kvdb5osal0qr1nm8x7"),
    ("fd", "on6vl0r2wpkeq9u3ts8jg7zbyc1xmhifd45a"),
    ("fe", "ljm0es2cfhwakqv6x4dgp8r1by9u7znt5io3"),
];

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum PickcodeError {
    #[error("negative id is not allowed: {0}")]
    NegativeId(String),
    #[error("invalid prefix: {0}")]
    InvalidPrefix(String),
    #[error("key error (unmapped prefix suffix): {0}")]
    UnknownSuffixKey(char),
    #[error("invalid integer literal for base {radix}: {value:?}")]
    InvalidInt { value: String, radix: u32 },
}

fn chars_to_string(chars: &[char]) -> String {
    chars.iter().collect()
}

/// Python sequence slice `s[start:stop]` with step 1.
fn py_slice(chars: &[char], start: isize, stop: Option<isize>) -> Vec<char> {
    let len = chars.len() as isize;
    let norm = |i: isize| {
        let v = if i < 0 { i.saturating_add(len) } else { i };
        v.clamp(0, len)
    };
    let s = norm(start);
    let e = norm(stop.unwrap_or(len));
    if s >= e {
        Vec::new()
    } else {
        chars[s as usize..e as usize].to_vec()
    }
}

fn is_file_prefix_char(c: char) -> bool {
    matches!(c, 'a' | 'b' | 'c' | 'd' | 'e')
}

fn is_dir_prefix_2(p: &str) -> bool {
    matches!(p, "fa" | "fb" | "fc" | "fd" | "fe")
}

fn prefix_source(prefix: &str) -> Result<&'static str, PickcodeError> {
    PREFIX_SOURCES
        .iter()
        .find(|(k, _)| *k == prefix)
        .map(|(_, src)| *src)
        .ok_or_else(|| PickcodeError::InvalidPrefix(prefix.to_owned()))
}

fn first_suffix_to_prefix(c: char) -> Result<&'static str, PickcodeError> {
    for (prefix, src) in PREFIX_SOURCES {
        let src_chars: Vec<char> = src.chars().collect();
        if let Some(idx) = src_chars.iter().position(|&x| x == '0')
            && ALPHABET_CHARS[idx] == c
        {
            return Ok(prefix);
        }
    }
    Err(PickcodeError::UnknownSuffixKey(c))
}

/// Forward translation table `PREFIX_TO_TRANSTAB[prefix]`.
fn translate_fwd(s: &str, prefix: &str) -> Result<String, PickcodeError> {
    let src: Vec<char> = prefix_source(prefix)?.chars().collect();
    Ok(s.chars()
        .map(|c| {
            src.iter()
                .position(|&x| x == c)
                .map(|i| ALPHABET_CHARS[i])
                .unwrap_or(c)
        })
        .collect())
}

/// Reverse translation table `PREFIX_TO_TRANSTAB_REV[prefix]`.
fn translate_rev(s: &str, prefix: &str) -> Result<String, PickcodeError> {
    let src: Vec<char> = prefix_source(prefix)?.chars().collect();
    Ok(s.chars()
        .map(|c| {
            ALPHABET_CHARS
                .iter()
                .position(|&x| x == c)
                .map(|i| src[i])
                .unwrap_or(c)
        })
        .collect())
}

pub fn b36encode(n: impl Into<BigInt>) -> String {
    let mut cur = n.into();
    if cur.is_negative() {
        return format!("-{}", b36encode(-cur));
    }
    if cur.is_zero() {
        return "0".to_owned();
    }
    let base = BigInt::from(36u32);
    let mut out = Vec::new();
    while !cur.is_zero() {
        let rem = &cur % &base;
        cur /= &base;
        let idx = rem.to_usize().unwrap_or(0);
        out.push(ALPHABET_CHARS[idx]);
    }
    out.iter().rev().collect()
}

pub fn b36decode(s: &str) -> Result<BigInt, PickcodeError> {
    parse_py_int(s, 36)
}

/// Python-compatible `int(s, radix)` for ASCII digits (supports surrounding
/// whitespace, sign, and single underscores between digits).
pub(crate) fn parse_py_int(s: &str, radix: u32) -> Result<BigInt, PickcodeError> {
    let t = s.trim();
    let (neg, body) = if let Some(rest) = t.strip_prefix('-') {
        (true, rest)
    } else if let Some(rest) = t.strip_prefix('+') {
        (false, rest)
    } else {
        (false, t)
    };
    if body.is_empty() {
        return Err(PickcodeError::InvalidInt {
            value: s.to_owned(),
            radix,
        });
    }
    let mut clean = String::with_capacity(body.len());
    let mut prev_underscore = true;
    for ch in body.chars() {
        if ch == '_' {
            if prev_underscore {
                return Err(PickcodeError::InvalidInt {
                    value: s.to_owned(),
                    radix,
                });
            }
            prev_underscore = true;
        } else {
            if !ch.is_ascii_alphanumeric() || ch.to_digit(radix).is_none() {
                return Err(PickcodeError::InvalidInt {
                    value: s.to_owned(),
                    radix,
                });
            }
            clean.push(ch);
            prev_underscore = false;
        }
    }
    if prev_underscore || clean.is_empty() {
        return Err(PickcodeError::InvalidInt {
            value: s.to_owned(),
            radix,
        });
    }
    let mut n =
        BigInt::parse_bytes(clean.as_bytes(), radix).ok_or_else(|| PickcodeError::InvalidInt {
            value: s.to_owned(),
            radix,
        })?;
    if neg {
        n = -n;
    }
    Ok(n)
}

pub fn get_stable_point(pickcode: &str) -> Result<String, PickcodeError> {
    let chars: Vec<char> = pickcode.chars().collect();
    let n = chars.len();
    if n < 4 {
        return Ok(format!("{}{}", "0".repeat(4 - n), pickcode));
    }
    let prefix: String = if n >= 6 && is_dir_prefix_2(&chars_to_string(&chars[0..2])) {
        chars_to_string(&chars[0..2])
    } else if n >= 5 && is_file_prefix_char(chars[0]) {
        chars[0].to_string()
    } else if chars[n - 4] == '0' {
        return Ok(chars_to_string(&chars[n - 4..]));
    } else {
        first_suffix_to_prefix(chars[n - 4])?.to_owned()
    };
    translate_rev(&chars_to_string(&chars[n - 4..]), &prefix)
}

pub fn is_valid_pickcode(pickcode: &str) -> Result<bool, PickcodeError> {
    if pickcode.is_empty() {
        return Ok(true);
    }
    if !pickcode
        .chars()
        .all(|c| c.is_ascii_digit() || c.is_ascii_lowercase())
    {
        return Ok(false);
    }
    let chars: Vec<char> = pickcode.chars().collect();
    let n = chars.len();
    let starts_f = chars[0] == 'f';
    if (starts_f && n < 7) || n < 6 {
        return Ok(false);
    }
    let prefix = if starts_f {
        chars_to_string(&chars[0..2])
    } else {
        chars[0].to_string()
    };
    // Python short-circuits `prefix in PREFIX_TO_TRANSTAB and ...`.
    if prefix_source(&prefix).is_err() {
        return Ok(false);
    }
    let expected_prefix = first_suffix_to_prefix(chars[n - 4])?;
    Ok(prefix == expected_prefix)
}

pub fn pickcode_to_id(pickcode: &str) -> Result<BigInt, PickcodeError> {
    if pickcode.is_empty() {
        return Ok(BigInt::zero());
    }
    let chars: Vec<char> = pickcode.chars().collect();
    let (prefix, cipher_chars) = if chars[0] == 'f' {
        (
            chars_to_string(&py_slice(&chars, 0, Some(2))),
            py_slice(&chars, 2, Some(-4)),
        )
    } else {
        (
            chars_to_string(&py_slice(&chars, 0, Some(1))),
            py_slice(&chars, 1, Some(-4)),
        )
    };
    prefix_source(&prefix)?;
    let cipher = translate_rev(&chars_to_string(&cipher_chars), &prefix)?;
    b36decode(&cipher)
}

pub fn id_to_pickcode(
    id: impl Into<BigInt>,
    stable_point: &str,
    prefix: &str,
) -> Result<String, PickcodeError> {
    let id = id.into();
    if id.is_zero() {
        return Ok(String::new());
    }
    if id.is_negative() {
        return Err(PickcodeError::NegativeId(id.to_string()));
    }

    let sp_chars: Vec<char> = stable_point.chars().collect();
    let len_sp = sp_chars.len();
    let mut prefix_ = if prefix.is_empty() {
        "a".to_owned()
    } else {
        prefix.to_owned()
    };
    let mut is_stable_point = true;
    let mut sp = stable_point.to_owned();

    if len_sp < 4 {
        sp = format!("{}{}", "0".repeat(4 - len_sp), stable_point);
    } else if len_sp >= 6 && is_dir_prefix_2(&chars_to_string(&sp_chars[0..2])) {
        prefix_ = chars_to_string(&sp_chars[0..2]);
        is_stable_point = false;
    } else if len_sp >= 5 && is_file_prefix_char(sp_chars[0]) {
        prefix_ = sp_chars[0].to_string();
        is_stable_point = false;
    } else if sp_chars[len_sp - 4] != '0' {
        prefix_ = first_suffix_to_prefix(sp_chars[len_sp - 4])?.to_owned();
        is_stable_point = false;
    }

    if len_sp > 4 {
        sp = chars_to_string(&py_slice(&sp_chars, -4, None));
    }

    // Python evaluates `transtab = PREFIX_TO_TRANSTAB[prefix or prefix_]` here,
    // before any branch reassigns `prefix_`.
    let table_prefix = if !prefix.is_empty() {
        prefix.to_owned()
    } else {
        prefix_.clone()
    };
    prefix_source(&table_prefix)?;

    let suffix = if is_stable_point {
        translate_fwd(&sp, &table_prefix)?
    } else if prefix.is_empty() || prefix == prefix_ {
        sp.clone()
    } else {
        let decoded_sp = translate_rev(&sp, &prefix_)?;
        prefix_ = prefix.to_owned();
        translate_fwd(&decoded_sp, &table_prefix)?
    };

    let cipher = translate_fwd(&b36encode(id), &table_prefix)?;
    Ok(format!("{prefix_}{cipher}{suffix}"))
}

/// Python `to_id` for string inputs.
pub fn to_id(pickcode: &str) -> Result<BigInt, PickcodeError> {
    if pickcode.is_empty() {
        return Ok(BigInt::zero());
    }
    let first = pickcode.chars().next().unwrap_or('\0');
    if matches!(first, 'a' | 'b' | 'c' | 'd' | 'e' | 'f') {
        pickcode_to_id(pickcode)
    } else {
        parse_py_int(pickcode, 10)
    }
}

/// Python `to_id` when given an integer directly.
pub fn to_id_from_int(id: impl Into<BigInt>) -> Result<BigInt, PickcodeError> {
    let id = id.into();
    if id.sign() == Sign::Minus {
        return Err(PickcodeError::NegativeId(id.to_string()));
    }
    Ok(id)
}

/// Python `to_pickcode` for string inputs. For integer IDs call `id_to_pickcode`
/// or `to_pickcode_from_int` to mirror `to_pickcode(int, ...)`.
pub fn to_pickcode(value: &str, stable_point: &str, prefix: &str) -> Result<String, PickcodeError> {
    if value.is_empty() {
        return Ok(String::new());
    }
    let first = value.chars().next().unwrap_or('\0');
    if matches!(first, 'a' | 'b' | 'c' | 'd' | 'e' | 'f') {
        return Ok(value.to_owned());
    }
    let n = parse_py_int(value, 10)?;
    id_to_pickcode(n, stable_point, prefix)
}

pub fn to_pickcode_from_int(
    id: impl Into<BigInt>,
    stable_point: &str,
    prefix: &str,
) -> Result<String, PickcodeError> {
    let id = id.into();
    if id.is_zero() {
        return Ok(String::new());
    }
    id_to_pickcode(id, stable_point, prefix)
}
