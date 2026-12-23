//! AML: the programs in a PC's ACPI tables, through which the firmware
//! tells of its batteries and other devices that nothing else describes.
//! This runs them as the ACPI specification (6.5, chapters 5.5, 19 and 20)
//! has it: definition blocks are loaded into a name space, then objects in
//! it are evaluated.
//!
//! Not there: loading tables from AML, events, and the resource macros
//! (ConcatenateResTemplate). Locks are taken for granted: one evaluation
//! runs at a time. A program that runs away is ended ([`STEPS`]).
#![no_std]

extern crate alloc;

mod exec;
mod field;
mod value;

use alloc::collections::BTreeMap;
use alloc::rc::Rc;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
pub use value::Value;
use value::{Object, Place};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    /// No object of this name.
    NotFound(String),
    /// The program ends in the middle of something, or it is not AML.
    Malformed,
    /// An operation this does not do.
    Unsupported(u16),
    /// An operand of a type the operation does not take.
    Type,
    /// Too many steps, or too deep.
    Runaway,
    /// The hardware does not answer, or there is no such address space.
    Hardware,
}

pub type Res<T> = Result<T, Error>;

/// What the programs reach outside themselves.
pub trait Hardware {
    /// Reads `bytes` (1, 2, 4 or 8) at `addr` of an address space: 0
    /// memory, 1 I/O ports, 2 PCI configuration (bus << 24 | device << 19
    /// | function << 16 | offset), 3 the embedded controller.
    fn read(&mut self, space: u8, addr: u64, bytes: u8) -> Res<u64>;
    fn write(&mut self, space: u8, addr: u64, bytes: u8, value: u64) -> Res<()>;
    fn sleep_ms(&mut self, ms: u64);
}

/// How many operations one evaluation may take.
pub const STEPS: u32 = 1 << 20;

/// How deep operations and calls may nest.
const DEPTH: u32 = 64;

/// A table's code, and which part of it.
#[derive(Clone, Debug)]
struct Code {
    table: Rc<[u8]>,
    at: usize,
    end: usize,
}

pub struct Aml<H: Hardware> {
    pub hw: H,
    names: BTreeMap<String, Object>,
    /// Integers have 64 bits (32 before ACPI 2).
    wide: bool,
    steps: u32,
    depth: u32,
}

/// `name`, as written in the code, from the scope `at`.
fn join(at: &str, name: &str) -> String {
    if name.starts_with('\\') {
        return name.to_string();
    }
    let mut at = at.to_string();
    let mut rest = name;
    while let Some(r) = rest.strip_prefix('^') {
        rest = r;
        at = parent(&at).unwrap_or("\\").to_string();
    }
    if rest.is_empty() {
        at
    } else if at == "\\" {
        at + rest
    } else {
        at + "." + rest
    }
}

/// The scope an absolute path is in.
fn parent(path: &str) -> Option<&str> {
    if path == "\\" {
        return None;
    }
    Some(path.rfind('.').map_or("\\", |i| &path[..i]))
}

/// The text of a compressed EISA id: "PNP0C0A".
fn eisa(id: u64) -> String {
    let v = (id as u32).swap_bytes();
    let mut s = String::new();
    for shift in [26, 21, 16] {
        s.push((b'@' + (v >> shift & 31) as u8) as char);
    }
    for shift in [12, 8, 4, 0] {
        s.push(char::from_digit(v >> shift & 15, 16).unwrap_or('0'));
    }
    s.to_uppercase()
}

impl<H: Hardware> Aml<H> {
    pub fn new(hw: H) -> Self {
        let mut names = BTreeMap::new();
        for s in ["\\", "\\_SB_", "\\_GPE", "\\_PR_", "\\_SI_", "\\_TZ_"] {
            names.insert(s.to_string(), Object::Scope);
        }
        names.insert("\\_GL_".into(), Object::Mutex);
        let os = Value::Str("Microsoft Windows NT".into());
        names.insert("\\_OS_".into(), Object::Value(os));
        names.insert("\\_REV".into(), Object::Value(Value::Int(2)));
        names.insert("\\_OSI".into(), Object::Osi);
        Aml {
            hw,
            names,
            wide: true,
            steps: 0,
            depth: 0,
        }
    }

    /// Loads a definition block (a DSDT or SSDT with its header). What is
    /// wrong in one device leaves out that device.
    pub fn load(&mut self, table: &[u8]) -> Res<()> {
        if table.len() < 36 {
            return Err(Error::Malformed);
        }
        if &table[..4] == b"DSDT" {
            self.wide = table[8] >= 2;
        }
        let code = Code {
            table: Rc::from(table),
            at: 36,
            end: table.len(),
        };
        self.steps = STEPS;
        self.run_table(code)
    }

    /// Evaluates an object: a name's value, a field's, or a method's.
    pub fn eval(&mut self, path: &str, args: &[Value]) -> Res<Value> {
        (self.steps, self.depth) = (STEPS, 0);
        let v = self.evaluate(path, args.to_vec())?;
        self.whole(v)
    }

    pub fn has(&self, path: &str) -> bool {
        self.names.contains_key(path)
    }

    /// `v`, and what is in it, with the names in it replaced by their
    /// values.
    fn whole(&mut self, v: Value) -> Res<Value> {
        Ok(match v {
            Value::Ref(Place::Node(p)) => match self.names.get(&p) {
                Some(Object::Value(_) | Object::Field { .. }) => self.evaluate(&p, Vec::new())?,
                _ => Value::Ref(Place::Node(p)),
            },
            Value::Pkg(l) => Value::Pkg(
                l.into_iter()
                    .map(|v| self.whole(v))
                    .collect::<Res<Vec<_>>>()?,
            ),
            v => v,
        })
    }

    /// The devices whose hardware or compatible id is `id` ("PNP0C0A") and
    /// that say they are there.
    pub fn devices(&mut self, id: &str) -> Vec<String> {
        let all: Vec<String> = self
            .names
            .iter()
            .filter(|(_, o)| matches!(o, Object::Device))
            .map(|(p, _)| p.clone())
            .collect();
        all.into_iter()
            .filter(|p| self.is_a(p, id) && self.present(p))
            .collect()
    }

    fn is_a(&mut self, device: &str, id: &str) -> bool {
        fn matches(v: &Value, id: &str) -> bool {
            match v {
                Value::Int(n) => eisa(*n) == id,
                Value::Str(s) => s == id,
                Value::Pkg(l) => l.iter().any(|v| matches(v, id)),
                _ => false,
            }
        }
        ["_HID", "_CID"].iter().any(|n| {
            let p = join(device, n);
            self.has(&p) && self.eval(&p, &[]).is_ok_and(|v| matches(&v, id))
        })
    }

    /// `_STA`: whether a device is there and works. (Without one, it is.)
    pub fn present(&mut self, device: &str) -> bool {
        let p = join(device, "_STA");
        !self.has(&p)
            || self
                .eval(&p, &[])
                .is_ok_and(|v| matches!(v, Value::Int(n) if n & 1 != 0))
    }

    /// An integer as wide as this machine's are.
    fn int(&self, v: u64) -> Value {
        Value::Int(if self.wide { v } else { v & 0xffff_ffff })
    }
}
