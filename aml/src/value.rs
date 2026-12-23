//! What names stand for, and the values they and variables have.

use crate::{Code, Error, Res};
use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Value {
    /// Nothing was stored yet.
    None,
    Int(u64),
    Str(String),
    Buf(Vec<u8>),
    Pkg(Vec<Value>),
    /// A reference (`RefOf`, `Index`, a name in a package).
    Ref(Place),
}

/// Where a value is kept.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Place {
    /// Nowhere: what is stored there is lost.
    Null,
    Node(String),
    Local(usize),
    Arg(usize),
    /// An element of what is kept elsewhere.
    Index(Box<Place>, usize),
}

#[derive(Clone, Debug)]
pub enum Object {
    Scope,
    Device,
    Value(Value),
    Method {
        args: usize,
        code: Code,
    },
    /// `_OSI`, which the system has.
    Osi,
    Region {
        space: u8,
        offset: u64,
        len: u64,
    },
    Field {
        from: Source,
        /// Its first bit and how many it has.
        bit: u64,
        len: u64,
        /// The access type and the update rule.
        flags: u8,
    },
    /// Part of a buffer.
    BufferField {
        buffer: Place,
        bit: usize,
        len: usize,
        /// Bytes however few they are (`CreateField`).
        bytes: bool,
    },
    Mutex,
    Event,
    Alias(String),
    /// A power resource, a thermal zone or a processor.
    Other,
}

/// What a field is part of. Names are looked up when it is used, from the
/// scope `at`: a table may define them later.
#[derive(Clone, Debug)]
pub enum Source {
    Region {
        at: String,
        region: String,
    },
    /// A register that chooses, another that has what was chosen.
    Index {
        at: String,
        index: String,
        data: String,
    },
    Bank {
        at: String,
        region: String,
        bank: String,
        value: u64,
    },
}

impl Value {
    pub fn as_int(&self) -> Res<u64> {
        match self {
            Value::Int(n) => Ok(*n),
            // Hexadecimal digits up to the first other character.
            Value::Str(s) => {
                let s = s.trim_start();
                let s = s.strip_prefix("0x").unwrap_or(s);
                let digits = s.bytes().take_while(u8::is_ascii_hexdigit).take(16);
                Ok(digits.fold(0, |n, c| n << 4 | (c as char).to_digit(16).unwrap() as u64))
            }
            Value::Buf(b) => Ok(b.iter().take(8).rev().fold(0, |n, &b| n << 8 | b as u64)),
            _ => Err(Error::Type),
        }
    }

    pub fn as_buf(&self, wide: bool) -> Res<Vec<u8>> {
        match self {
            Value::Int(n) => Ok(n.to_le_bytes()[..if wide { 8 } else { 4 }].to_vec()),
            Value::Str(s) => Ok(s.bytes().chain([0]).collect()),
            Value::Buf(b) => Ok(b.clone()),
            _ => Err(Error::Type),
        }
    }

    pub fn as_str(&self, wide: bool) -> Res<String> {
        use core::fmt::Write;
        let mut s = String::new();
        match self {
            Value::Int(n) if wide => write!(s, "{n:016X}").unwrap(),
            Value::Int(n) => write!(s, "{n:08X}").unwrap(),
            Value::Str(t) => s = t.clone(),
            Value::Buf(b) => {
                for (i, b) in b.iter().enumerate() {
                    write!(s, "{}{b:02X}", if i > 0 { " " } else { "" }).unwrap();
                }
            }
            _ => return Err(Error::Type),
        }
        Ok(s)
    }
}
