//! Runs code: the terms of a table when it is loaded, and of methods.

use crate::value::{Object, Place, Source, Value};
use crate::{Aml, Code, DEPTH, Error, Hardware, Res, join, parent};
use alloc::boxed::Box;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

/// What a call has of its own.
pub(crate) struct Frame {
    scope: String,
    locals: [Value; 8],
    args: [Value; 7],
    /// The names it made, which go when it ends; None while loading.
    made: Option<Vec<String>>,
}

/// What comes after a term.
enum Flow {
    Next(Value),
    Break,
    Continue,
    Return(Value),
}

impl Frame {
    /// A call's, in the scope `scope`. On the heap, and made in a function
    /// of its own: calls nest, and the kernel's stacks are small.
    #[inline(never)]
    fn new(scope: String, args: Vec<Value>, made: Option<Vec<String>>) -> Box<Frame> {
        let mut args = args.into_iter();
        Box::new(Frame {
            scope,
            locals: [const { Value::None }; 8],
            args: core::array::from_fn(|_| args.next().unwrap_or(Value::None)),
            made,
        })
    }
}

const NEXT: Flow = Flow::Next(Value::None);

impl Code {
    fn more(&self) -> bool {
        self.at < self.end
    }

    fn peek(&self) -> Res<u8> {
        if !self.more() {
            return Err(Error::Malformed);
        }
        Ok(self.table[self.at])
    }

    fn byte(&mut self) -> Res<u8> {
        let b = self.peek()?;
        self.at += 1;
        Ok(b)
    }

    /// A number of `n` bytes.
    fn number(&mut self, n: usize) -> Res<u64> {
        let mut v = 0;
        for i in 0..n {
            v |= (self.byte()? as u64) << (8 * i);
        }
        Ok(v)
    }

    /// The number that packages and fields begin with.
    fn length(&mut self) -> Res<usize> {
        let first = self.byte()? as usize;
        let more = first >> 6;
        if more == 0 {
            return Ok(first);
        }
        let mut v = first & 15;
        for i in 0..more {
            v |= (self.byte()? as usize) << (4 + 8 * i);
        }
        Ok(v)
    }

    /// The code of the package that begins here; this goes on after it.
    fn package(&mut self) -> Res<Code> {
        let start = self.at;
        let end = start + self.length()?;
        if end > self.end || end < self.at {
            return Err(Error::Malformed);
        }
        let inside = Code {
            table: self.table.clone(),
            at: self.at,
            end,
        };
        self.at = end;
        Ok(inside)
    }

    fn segment(&mut self, to: &mut String) -> Res<()> {
        for i in 0..4 {
            let b = self.byte()?;
            let good = b.is_ascii_uppercase() || b == b'_' || i > 0 && b.is_ascii_digit();
            if !good {
                return Err(Error::Malformed);
            }
            to.push(b as char);
        }
        Ok(())
    }

    /// A name as it is written: "\\_SB_.BAT0", "^FOO_", "" for none.
    fn name(&mut self) -> Res<String> {
        let mut s = String::new();
        while matches!(self.peek()?, b'\\' | b'^') {
            s.push(self.byte()? as char);
        }
        let count = match self.peek()? {
            0 => {
                self.at += 1;
                0
            }
            0x2e => {
                self.at += 1;
                2
            }
            0x2f => {
                self.at += 1;
                self.byte()?
            }
            _ => 1,
        };
        for i in 0..count {
            if i > 0 {
                s.push('.');
            }
            self.segment(&mut s)?;
        }
        Ok(s)
    }

    fn at_name(&self) -> bool {
        matches!(
            self.peek(),
            Ok(b'\\' | b'^' | b'_' | b'A'..=b'Z' | 0x2e | 0x2f)
        )
    }
}

impl<H: Hardware> Aml<H> {
    /// The absolute path of the object `name` means in the scope `at`: a
    /// single segment is looked for in the scopes around it too.
    pub(crate) fn find(&self, at: &str, name: &str) -> Option<String> {
        let mut path = join(at, name);
        if !self.has(&path) && !name.is_empty() && !name.contains(['\\', '^', '.']) {
            let mut scope = at;
            while let Some(up) = parent(scope) {
                scope = up;
                path = join(scope, name);
                if self.has(&path) {
                    break;
                }
            }
        }
        for _ in 0..8 {
            match self.names.get(&path)? {
                Object::Alias(to) => path = to.clone(),
                _ => return Some(path),
            }
        }
        None
    }

    fn found(&self, at: &str, name: &str) -> Res<String> {
        self.find(at, name)
            .ok_or_else(|| Error::NotFound(join(at, name)))
    }

    pub(crate) fn run_table(&mut self, mut code: Code) -> Res<()> {
        let mut f = Frame::new("\\".into(), Vec::new(), None);
        self.list(&mut f, &mut code).map(|_| ())
    }

    /// The value of the object at `path`: a method is called.
    pub(crate) fn evaluate(&mut self, path: &str, args: Vec<Value>) -> Res<Value> {
        let object = self
            .names
            .get(path)
            .ok_or_else(|| Error::NotFound(path.into()))?;
        match object {
            Object::Value(v) => Ok(v.clone()),
            Object::Method { code, .. } => {
                let code = code.clone();
                self.call(path, code, args)
            }
            Object::Osi => {
                // What Linux says too: firmware asks for the newest Windows
                // it knows, and offers less to anything else.
                let known =
                    matches!(args.first(), Some(Value::Str(s)) if s.starts_with("Windows 20"));
                Ok(self.int(if known { !0 } else { 0 }))
            }
            Object::Field { .. } => self.read_field(path),
            Object::BufferField { .. } => Err(Error::Type),
            _ => Ok(Value::Ref(Place::Node(path.into()))),
        }
    }

    #[inline(never)]
    fn call(&mut self, path: &str, mut code: Code, args: Vec<Value>) -> Res<Value> {
        let mut f = Frame::new(path.into(), args, Some(Vec::new()));
        let r = self.list(&mut f, &mut code);
        for n in f.made.into_iter().flatten() {
            self.names.remove(&n);
        }
        match r? {
            Flow::Return(v) => Ok(v),
            _ => Ok(Value::None),
        }
    }

    /// Terms one after the other to the end of `code`.
    fn list(&mut self, f: &mut Frame, code: &mut Code) -> Res<Flow> {
        while code.more() {
            match self.term(f, code)? {
                Flow::Next(_) => {}
                other => return Ok(other),
            }
        }
        Ok(NEXT)
    }

    /// The terms in a device or scope. While a table is loaded, a mistake
    /// costs what is left of this one only.
    fn inside(&mut self, f: &mut Frame, path: String, mut code: Code) -> Res<()> {
        let before = core::mem::replace(&mut f.scope, path);
        let r = self.list(f, &mut code);
        f.scope = before;
        match r {
            Err(e) if f.made.is_some() || e == Error::Runaway => Err(e),
            _ => Ok(()),
        }
    }

    fn make(&mut self, f: &mut Frame, name: &str, object: Object) -> String {
        let path = join(&f.scope, name);
        if let Some(made) = &mut f.made
            && !self.names.contains_key(&path)
        {
            made.push(path.clone());
        }
        self.names.insert(path.clone(), object);
        path
    }

    fn value(&mut self, f: &mut Frame, code: &mut Code) -> Res<Value> {
        match self.term(f, code)? {
            Flow::Next(v) => Ok(v),
            _ => Err(Error::Malformed),
        }
    }

    /// A value, with a reference followed to what is there.
    fn operand(&mut self, f: &mut Frame, code: &mut Code) -> Res<Value> {
        let v = self.value(f, code)?;
        match v {
            Value::Ref(p) => self.fetch(f, &p),
            v => Ok(v),
        }
    }

    fn number(&mut self, f: &mut Frame, code: &mut Code) -> Res<u64> {
        self.operand(f, code)?.as_int()
    }

    fn term(&mut self, f: &mut Frame, code: &mut Code) -> Res<Flow> {
        if self.steps == 0 || self.depth == DEPTH {
            return Err(Error::Runaway);
        }
        self.steps -= 1;
        self.depth += 1;
        let r = self.any_term(f, code);
        self.depth -= 1;
        r
    }

    #[inline(never)]
    fn any_term(&mut self, f: &mut Frame, code: &mut Code) -> Res<Flow> {
        if code.at_name() {
            return self.name_term(f, code).map(Flow::Next);
        }
        let op = code.byte()?;
        match op {
            0xa0 => self.if_term(f, code),
            0xa2 => self.while_term(f, code),
            0xa3 | 0xcc => Ok(NEXT),
            0x9f => Ok(Flow::Continue),
            0xa5 => Ok(Flow::Break),
            0xa4 => {
                let v = self.value(f, code)?;
                Ok(Flow::Return(v))
            }
            0x06 | 0x08 | 0x10 | 0x14 | 0x15 | 0x8a..=0x8d | 0x8f => {
                self.naming(f, code, op).map(|()| NEXT)
            }
            0x5b => {
                let op = code.byte()?;
                match op {
                    0x01 | 0x02 | 0x13 | 0x80..=0x87 => {
                        self.extended_naming(f, code, op).map(|()| NEXT)
                    }
                    _ => self.extended(f, code, op).map(Flow::Next),
                }
            }
            0x00 | 0x01 | 0xff | 0x0a..=0x0e | 0x11..=0x13 | 0x60..=0x6e => {
                self.data(f, code, op).map(Flow::Next)
            }
            _ => self.operation(f, code, op).map(Flow::Next),
        }
    }

    /// A name where a value is wanted: the object's, or the method's result.
    #[inline(never)]
    fn name_term(&mut self, f: &mut Frame, code: &mut Code) -> Res<Value> {
        let name = code.name()?;
        let path = self.found(&f.scope, &name)?;
        let count = match self.names.get(&path) {
            Some(Object::Method { args, .. }) => *args,
            Some(Object::Osi) => 1,
            Some(Object::BufferField { .. }) => return self.fetch(f, &Place::Node(path)),
            _ => 0,
        };
        let mut args = Vec::with_capacity(count);
        for _ in 0..count {
            args.push(self.value(f, code)?);
        }
        self.evaluate(&path, args)
    }

    #[inline(never)]
    fn if_term(&mut self, f: &mut Frame, code: &mut Code) -> Res<Flow> {
        let mut then = code.package()?;
        let yes = self.number(f, &mut then)? != 0;
        let otherwise = if code.more() && code.peek()? == 0xa1 {
            code.at += 1;
            Some(code.package()?)
        } else {
            None
        };
        match (yes, otherwise) {
            (true, _) => self.list(f, &mut then),
            (false, Some(mut c)) => self.list(f, &mut c),
            (false, None) => Ok(NEXT),
        }
    }

    #[inline(never)]
    fn while_term(&mut self, f: &mut Frame, code: &mut Code) -> Res<Flow> {
        let body = code.package()?;
        loop {
            let mut c = body.clone();
            // (An empty one takes steps too.)
            self.steps = self.steps.checked_sub(1).ok_or(Error::Runaway)?;
            if self.number(f, &mut c)? == 0 {
                return Ok(NEXT);
            }
            match self.list(f, &mut c)? {
                Flow::Break => return Ok(NEXT),
                Flow::Return(v) => return Ok(Flow::Return(v)),
                _ => {}
            }
        }
    }

    /// Constants, buffers, packages, and variables.
    #[inline(never)]
    fn data(&mut self, f: &mut Frame, code: &mut Code, op: u8) -> Res<Value> {
        Ok(match op {
            0x00 => Value::Int(0),
            0x01 => Value::Int(1),
            0xff => self.int(!0),
            0x0a => Value::Int(code.number(1)?),
            0x0b => Value::Int(code.number(2)?),
            0x0c => Value::Int(code.number(4)?),
            0x0e => {
                let v = code.number(8)?;
                self.int(v)
            }
            0x0d => {
                let mut s = String::new();
                loop {
                    match code.byte()? {
                        0 => break,
                        b => s.push(b as char),
                    }
                }
                Value::Str(s)
            }
            0x11 => {
                let mut c = code.package()?;
                let len = self.number(f, &mut c)? as usize;
                let mut b = c.table[c.at..c.end].to_vec();
                if len > 1 << 16 {
                    return Err(Error::Malformed);
                }
                b.resize(len.max(b.len()), 0);
                Value::Buf(b)
            }
            0x12 | 0x13 => {
                let mut c = code.package()?;
                let len = match op {
                    0x12 => c.byte()? as usize,
                    _ => self.number(f, &mut c)? as usize,
                };
                if len > 1 << 12 {
                    return Err(Error::Malformed);
                }
                let mut l = Vec::new();
                while c.more() {
                    // A name stands for the object, not for its value now.
                    l.push(if c.at_name() {
                        let n = c.name()?;
                        let path = self.find(&f.scope, &n);
                        Value::Ref(Place::Node(path.unwrap_or_else(|| join(&f.scope, &n))))
                    } else {
                        self.value(f, &mut c)?
                    });
                }
                l.resize(len.max(l.len()), Value::None);
                Value::Pkg(l)
            }
            0x60..=0x67 => f.locals[op as usize - 0x60].clone(),
            _ => f.args[op as usize - 0x68].clone(),
        })
    }

    /// Where a result goes, or what an operation is about.
    fn place(&mut self, f: &mut Frame, code: &mut Code) -> Res<Place> {
        if code.at_name() {
            let n = code.name()?;
            return self.found(&f.scope, &n).map(Place::Node);
        }
        match code.peek()? {
            0x00 => {
                code.at += 1;
                Ok(Place::Null)
            }
            op @ 0x60..=0x67 => {
                code.at += 1;
                Ok(Place::Local(op as usize - 0x60))
            }
            op @ 0x68..=0x6e => {
                code.at += 1;
                Ok(Place::Arg(op as usize - 0x68))
            }
            0x5b if code.table.get(code.at + 1) == Some(&0x31) => {
                code.at += 2;
                Ok(Place::Null)
            }
            _ => match self.value(f, code)? {
                Value::Ref(p) => Ok(p),
                _ => Err(Error::Type),
            },
        }
    }

    /// What is kept at `p`.
    pub(crate) fn fetch(&mut self, f: &Frame, p: &Place) -> Res<Value> {
        match p {
            Place::Null => Ok(Value::None),
            Place::Local(i) => Ok(f.locals[*i].clone()),
            Place::Arg(i) => Ok(f.args[*i].clone()),
            Place::Node(path) => {
                if let Some(Object::BufferField {
                    buffer,
                    bit,
                    len,
                    bytes,
                }) = self.names.get(path)
                {
                    let (buffer, bit, len, bytes) = (buffer.clone(), *bit, *len, *bytes);
                    let Value::Buf(b) = self.fetch(f, &buffer)? else {
                        return Err(Error::Type);
                    };
                    return Ok(match self.bits(&b, bit, len) {
                        Value::Int(n) if bytes => {
                            Value::Buf(n.to_le_bytes()[..len.div_ceil(8)].to_vec())
                        }
                        v => v,
                    });
                }
                self.evaluate(path, Vec::new())
            }
            Place::Index(of, i) => match self.fetch(f, of)? {
                Value::Pkg(l) => l.get(*i).cloned().ok_or(Error::Type),
                Value::Buf(b) => b.get(*i).map(|&b| Value::Int(b as u64)).ok_or(Error::Type),
                Value::Str(s) => {
                    let b = s.as_bytes().get(*i);
                    b.map(|&b| Value::Int(b as u64)).ok_or(Error::Type)
                }
                _ => Err(Error::Type),
            },
        }
    }

    /// `len` bits of `b`: an integer if they fit one.
    pub(crate) fn bits(&self, b: &[u8], bit: usize, len: usize) -> Value {
        let at = |i: usize| b.get(i / 8).is_some_and(|v| v >> (i % 8) & 1 != 0);
        if len <= if self.wide { 64 } else { 32 } {
            Value::Int((0..len).fold(0, |n, i| n | (at(bit + i) as u64) << i))
        } else {
            let byte =
                |k: usize| (0..8.min(len - k)).fold(0, |n, i| n | (at(bit + k + i) as u8) << i);
            Value::Buf((0..len).step_by(8).map(byte).collect())
        }
    }

    /// Keeps `v` at `p`. What has a type already gets `v` as that
    /// (`Store`), or becomes `v` (`CopyObject`, with `copy`).
    fn store(&mut self, f: &mut Frame, p: &Place, v: Value, copy: bool) -> Res<()> {
        match p {
            Place::Null => Ok(()),
            Place::Local(i) => {
                f.locals[*i] = v;
                Ok(())
            }
            Place::Arg(i) => match f.args[*i].clone() {
                // Through a reference that was passed.
                Value::Ref(to) if !copy => self.store(f, &to, v, false),
                _ => {
                    f.args[*i] = v;
                    Ok(())
                }
            },
            Place::Node(path) => {
                let wide = self.wide;
                match self.names.get_mut(path) {
                    Some(Object::Value(old)) => {
                        *old = match (&*old, &v) {
                            (_, Value::Ref(_) | Value::Pkg(_)) => v,
                            (Value::Int(_), _) if !copy => Value::Int(v.as_int()?),
                            (Value::Str(_), _) if !copy => Value::Str(v.as_str(wide)?),
                            (Value::Buf(b), _) if !copy && !b.is_empty() => {
                                // A buffer keeps its length.
                                let mut new = v.as_buf(wide)?;
                                new.resize(b.len(), 0);
                                Value::Buf(new)
                            }
                            _ => v,
                        };
                        Ok(())
                    }
                    Some(Object::Field { .. }) => self.write_field(path, &v),
                    Some(Object::BufferField {
                        buffer, bit, len, ..
                    }) => {
                        let (buffer, bit, len) = (buffer.clone(), *bit, *len);
                        let from = v.as_buf(true)?;
                        let Value::Buf(mut b) = self.fetch(f, &buffer)? else {
                            return Err(Error::Type);
                        };
                        for i in 0..len {
                            let on = from.get(i / 8).is_some_and(|v| v >> (i % 8) & 1 != 0);
                            let at = b.get_mut((bit + i) / 8).ok_or(Error::Type)?;
                            *at = *at & !(1 << ((bit + i) % 8)) | (on as u8) << ((bit + i) % 8);
                        }
                        self.store(f, &buffer, Value::Buf(b), true)
                    }
                    _ => Err(Error::Type),
                }
            }
            Place::Index(of, i) => {
                let mut whole = self.fetch(f, of)?;
                match &mut whole {
                    Value::Pkg(l) => *l.get_mut(*i).ok_or(Error::Type)? = v,
                    Value::Buf(b) => *b.get_mut(*i).ok_or(Error::Type)? = v.as_int()? as u8,
                    _ => return Err(Error::Type),
                }
                // (An argument that is a reference: what it refers to.)
                self.store(f, of, whole, !matches!(**of, Place::Arg(_)))
            }
        }
    }

    /// Terms that make names.
    #[inline(never)]
    fn naming(&mut self, f: &mut Frame, code: &mut Code, op: u8) -> Res<()> {
        match op {
            0x06 => {
                let (from, name) = (code.name()?, code.name()?);
                let to = self
                    .find(&f.scope, &from)
                    .unwrap_or_else(|| join(&f.scope, &from));
                self.make(f, &name, Object::Alias(to));
            }
            0x08 => {
                let name = code.name()?;
                let v = self.value(f, code)?;
                self.make(f, &name, Object::Value(v));
            }
            0x10 => {
                let mut c = code.package()?;
                let name = c.name()?;
                let path = self
                    .find(&f.scope, &name)
                    .unwrap_or_else(|| join(&f.scope, &name));
                self.inside(f, path, c)?;
            }
            0x14 => {
                let mut c = code.package()?;
                let name = c.name()?;
                let flags = c.byte()?;
                let args = flags as usize & 7;
                self.make(f, &name, Object::Method { args, code: c });
            }
            // External: only for a disassembler.
            0x15 => {
                code.name()?;
                code.number(2)?;
            }
            _ => {
                let bits = match op {
                    0x8a => 32,
                    0x8b => 16,
                    0x8c => 8,
                    0x8d => 1,
                    _ => 64,
                };
                let buffer = self.place(f, code)?;
                let at = self.number(f, code)? as usize;
                let bit = if bits == 1 { at } else { at.saturating_mul(8) };
                let name = code.name()?;
                let len = bits;
                self.make(
                    f,
                    &name,
                    Object::BufferField {
                        buffer,
                        bit,
                        len,
                        bytes: false,
                    },
                );
            }
        }
        Ok(())
    }

    #[inline(never)]
    fn extended_naming(&mut self, f: &mut Frame, code: &mut Code, op: u8) -> Res<()> {
        match op {
            0x01 => {
                let name = code.name()?;
                code.byte()?;
                self.make(f, &name, Object::Mutex);
            }
            0x02 => {
                let name = code.name()?;
                self.make(f, &name, Object::Event);
            }
            0x13 => {
                let buffer = self.place(f, code)?;
                let bit = self.number(f, code)? as usize;
                let len = self.number(f, code)? as usize;
                let name = code.name()?;
                if len > 1 << 16 {
                    return Err(Error::Malformed);
                }
                self.make(
                    f,
                    &name,
                    Object::BufferField {
                        buffer,
                        bit,
                        len,
                        bytes: true,
                    },
                );
            }
            0x80 => {
                let name = code.name()?;
                let space = code.byte()?;
                let offset = self.number(f, code)?;
                let len = self.number(f, code)?;
                self.make(f, &name, Object::Region { space, offset, len });
            }
            0x81 | 0x86 | 0x87 => {
                let mut c = code.package()?;
                let at = f.scope.clone();
                let first = c.name()?;
                let from = match op {
                    0x81 => Source::Region { at, region: first },
                    0x86 => Source::Index {
                        at,
                        index: first,
                        data: c.name()?,
                    },
                    _ => {
                        let bank = c.name()?;
                        let value = self.number(f, &mut c)?;
                        Source::Bank {
                            at,
                            region: first,
                            bank,
                            value,
                        }
                    }
                };
                self.fields(f, &mut c, from)?;
            }
            0x82 => {
                let mut c = code.package()?;
                let name = c.name()?;
                let path = self.make(f, &name, Object::Device);
                self.inside(f, path, c)?;
            }
            // Processors, power resources, thermal zones: with numbers of
            // no use here.
            _ => {
                let mut c = code.package()?;
                let name = c.name()?;
                let path = self.make(f, &name, Object::Other);
                c.number(match op {
                    0x83 => 6,
                    0x84 => 3,
                    _ => 0,
                })?;
                self.inside(f, path, c)?;
            }
        }
        Ok(())
    }

    /// The names of a field's parts.
    fn fields(&mut self, f: &mut Frame, c: &mut Code, from: Source) -> Res<()> {
        let mut flags = c.byte()?;
        let mut bit = 0u64;
        while c.more() {
            match c.peek()? {
                0x00 => {
                    c.at += 1;
                    bit += c.length()? as u64;
                }
                kind @ (0x01 | 0x03) => {
                    c.at += 1;
                    flags = flags & !15 | c.byte()? & 15;
                    c.number(if kind == 1 { 1 } else { 2 })?;
                }
                0x02 => {
                    c.at += 1;
                    if c.at_name() {
                        c.name()?;
                    } else {
                        self.value(f, c)?;
                    }
                }
                _ => {
                    let mut name = String::new();
                    c.segment(&mut name)?;
                    let len = c.length()? as u64;
                    let from = from.clone();
                    self.make(
                        f,
                        &name,
                        Object::Field {
                            from,
                            bit,
                            len,
                            flags,
                        },
                    );
                    bit += len;
                }
            }
        }
        Ok(())
    }

    #[inline(never)]
    fn extended(&mut self, f: &mut Frame, code: &mut Code, op: u8) -> Res<Value> {
        Ok(match op {
            // CondRefOf
            0x12 => {
                let from = match self.place(f, code) {
                    Ok(p) => Some(p),
                    Err(Error::NotFound(_)) => None,
                    Err(e) => return Err(e),
                };
                let to = self.place(f, code)?;
                let there = from.is_some();
                if let Some(p) = from {
                    self.store(f, &to, Value::Ref(p), true)?;
                }
                self.int(if there { !0 } else { 0 })
            }
            // Stall (microseconds), Sleep.
            0x21 => {
                let us = self.number(f, code)?;
                self.hw.sleep_ms(us.min(1000).div_ceil(1000));
                Value::None
            }
            0x22 => {
                let ms = self.number(f, code)?;
                // They count too, so that waiting for ever ends.
                let ms = ms.min(2000);
                let cost = ms as u32 * (crate::STEPS / 10_000);
                self.steps = self.steps.checked_sub(cost).ok_or(Error::Runaway)?;
                self.hw.sleep_ms(ms);
                Value::None
            }
            // Acquire: got it (0). Release.
            0x23 => {
                self.place(f, code)?;
                code.number(2)?;
                Value::Int(0)
            }
            0x24 | 0x26 | 0x27 => {
                self.place(f, code)?;
                Value::None
            }
            // From and to binary-coded decimals.
            0x28 | 0x29 => {
                let v = self.number(f, code)?;
                let (from, to) = if op == 0x28 { (16, 10) } else { (10, 16) };
                let (mut n, mut unit, mut left) = (0u64, 1u64, v);
                while left != 0 {
                    n = n.wrapping_add((left % from).wrapping_mul(unit));
                    (left, unit) = (left / from, unit.wrapping_mul(to));
                }
                self.result(f, code, n)?
            }
            0x30 => Value::Int(2),
            0x31 => Value::None,
            0x33 => Value::Int(0),
            _ => return Err(Error::Unsupported(0x5b00 | op as u16)),
        })
    }

    /// Stores a number where the code says, and has it as the value.
    fn result(&mut self, f: &mut Frame, code: &mut Code, n: u64) -> Res<Value> {
        let v = self.int(n);
        let to = self.place(f, code)?;
        self.store(f, &to, v.clone(), false)?;
        Ok(v)
    }

    #[inline(never)]
    fn operation(&mut self, f: &mut Frame, code: &mut Code, op: u8) -> Res<Value> {
        let truth = |s: &Self, b: bool| s.int(if b { !0 } else { 0 });
        Ok(match op {
            // Store, CopyObject
            0x70 | 0x9d => {
                let v = match self.value(f, code)? {
                    // A device's or method's name: a reference stays.
                    Value::None => Value::Int(0),
                    v => v,
                };
                let to = self.place(f, code)?;
                self.store(f, &to, v.clone(), op == 0x9d)?;
                v
            }
            0x71 => Value::Ref(self.place(f, code)?),
            0x83 => {
                let v = self.value(f, code)?;
                match v {
                    Value::Ref(p) => self.fetch(f, &p)?,
                    Value::Str(s) => {
                        let path = self.found(&f.scope, &s)?;
                        self.fetch(f, &Place::Node(path))?
                    }
                    _ => return Err(Error::Type),
                }
            }
            // Index
            0x88 => {
                let of = if code.at_name() || matches!(code.peek()?, 0x60..=0x6e) {
                    self.place(f, code)?
                } else {
                    match self.value(f, code)? {
                        Value::Ref(p) => p,
                        // Of a value that is nowhere: kept in a name of its
                        // own while the method runs.
                        v => {
                            let name = "~".to_string() + &self.steps.to_string();
                            Place::Node(self.make(f, &name, Object::Value(v)))
                        }
                    }
                };
                // An argument that refers to a package: that package.
                let of = match (&of, self.fetch(f, &of)?) {
                    (Place::Arg(_) | Place::Local(_), Value::Ref(p)) => p,
                    _ => of,
                };
                let i = self.number(f, code)? as usize;
                let r = Value::Ref(Place::Index(Box::new(of), i));
                let to = self.place(f, code)?;
                self.store(f, &to, r.clone(), true)?;
                r
            }
            0x72 | 0x74 | 0x77 | 0x79..=0x7f | 0x85 => {
                let (a, b) = (self.number(f, code)?, self.number(f, code)?);
                let n = match op {
                    0x72 => a.wrapping_add(b),
                    0x74 => a.wrapping_sub(b),
                    0x77 => a.wrapping_mul(b),
                    0x79 => a.checked_shl(b.min(64) as u32).unwrap_or(0),
                    0x7a => a.checked_shr(b.min(64) as u32).unwrap_or(0),
                    0x7b => a & b,
                    0x7c => !(a & b),
                    0x7d => a | b,
                    0x7e => !(a | b),
                    0x7f => a ^ b,
                    _ => a.checked_rem(b).ok_or(Error::Type)?,
                };
                self.result(f, code, n)?
            }
            0x75 | 0x76 => {
                let at = self.place(f, code)?;
                let n = self.fetch(f, &at)?.as_int()?;
                let n = if op == 0x75 {
                    n.wrapping_add(1)
                } else {
                    n.wrapping_sub(1)
                };
                let v = self.int(n);
                self.store(f, &at, v.clone(), false)?;
                v
            }
            // Divide: remainder, then quotient.
            0x78 => {
                let (a, b) = (self.number(f, code)?, self.number(f, code)?);
                if b == 0 {
                    return Err(Error::Type);
                }
                self.result(f, code, a % b)?;
                self.result(f, code, a / b)?
            }
            0x80 => {
                let n = self.number(f, code)?;
                self.result(f, code, !n)?
            }
            0x81 | 0x82 => {
                let n = self.number(f, code)?;
                let at = match (n, op) {
                    (0, _) => 0,
                    (n, 0x81) => 64 - n.leading_zeros(),
                    (n, _) => n.trailing_zeros() + 1,
                };
                self.result(f, code, at as u64)?
            }
            0x73 => self.concatenate(f, code)?,
            // Notify: nobody listens.
            0x86 => {
                self.place(f, code)?;
                self.number(f, code)?;
                Value::None
            }
            0x87 | 0x8e => {
                let at = self.place(f, code)?;
                let v = match self.fetch(f, &at)? {
                    Value::Ref(p) => self.fetch(f, &p)?,
                    v => v,
                };
                Value::Int(match (op, v) {
                    (0x87, Value::Int(_)) => {
                        if self.wide {
                            8
                        } else {
                            4
                        }
                    }
                    (0x87, Value::Str(s)) => s.len() as u64,
                    (0x87, Value::Buf(b)) => b.len() as u64,
                    (0x87, Value::Pkg(l)) => l.len() as u64,
                    (0x87, _) => return Err(Error::Type),
                    (_, Value::None) => 0,
                    (_, Value::Int(_)) => 1,
                    (_, Value::Str(_)) => 2,
                    (_, Value::Buf(_)) => 3,
                    (_, Value::Pkg(_)) => 4,
                    (_, Value::Ref(_)) => 6,
                })
            }
            0x90 | 0x91 => {
                let (a, b) = (self.number(f, code)? != 0, self.number(f, code)? != 0);
                truth(self, if op == 0x90 { a && b } else { a || b })
            }
            0x92 => {
                // LNot, and with a comparison after it that one's opposite.
                let n = self.number(f, code)?;
                truth(self, n == 0)
            }
            0x93..=0x95 => {
                let (a, b) = (self.operand(f, code)?, self.operand(f, code)?);
                let order = match &a {
                    Value::Str(s) => s.as_str().cmp(&b.as_str(self.wide)?),
                    Value::Buf(s) => s.as_slice().cmp(&b.as_buf(self.wide)?),
                    _ => a.as_int()?.cmp(&b.as_int()?),
                };
                truth(
                    self,
                    match op {
                        0x93 => order.is_eq(),
                        0x94 => order.is_gt(),
                        _ => order.is_lt(),
                    },
                )
            }
            0x96..=0x99 | 0x9c | 0x9e => self.conversion(f, code, op)?,
            0x89 => self.match_in(f, code)?,
            _ => return Err(Error::Unsupported(op as u16)),
        })
    }

    fn put(&mut self, f: &mut Frame, code: &mut Code, v: Value) -> Res<Value> {
        let to = self.place(f, code)?;
        self.store(f, &to, v.clone(), false)?;
        Ok(v)
    }

    #[inline(never)]
    fn concatenate(&mut self, f: &mut Frame, code: &mut Code) -> Res<Value> {
        let (a, b) = (self.operand(f, code)?, self.operand(f, code)?);
        let v = match a {
            Value::Str(a) => Value::Str(a + &b.as_str(self.wide)?),
            a => {
                let mut l = a.as_buf(self.wide)?;
                // (A string after bytes comes without its end.)
                match &b {
                    Value::Str(s) => l.extend(s.bytes()),
                    b => l.extend(b.as_buf(self.wide)?),
                }
                Value::Buf(l)
            }
        };
        self.put(f, code, v)
    }

    #[inline(never)]
    fn conversion(&mut self, f: &mut Frame, code: &mut Code, op: u8) -> Res<Value> {
        let v = self.operand(f, code)?;
        let v = match op {
            0x96 => Value::Buf(v.as_buf(self.wide)?),
            // ToDecimalString, ToHexString
            0x97 | 0x98 => match v {
                Value::Str(s) => Value::Str(s),
                Value::Buf(b) => {
                    let show = |b: &u8| match op {
                        0x97 => alloc::format!("{b}"),
                        _ => alloc::format!("0x{b:02X}"),
                    };
                    Value::Str(b.iter().map(show).collect::<Vec<_>>().join(","))
                }
                v if op == 0x97 => Value::Str(alloc::format!("{}", v.as_int()?)),
                v => Value::Str(alloc::format!("0x{:X}", v.as_int()?)),
            },
            0x99 => match &v {
                Value::Str(s) if !s.trim_start().starts_with("0x") => {
                    let digits = s.trim_start().bytes().take_while(u8::is_ascii_digit);
                    let n = digits.fold(0u64, |n, c| {
                        n.wrapping_mul(10).wrapping_add((c - b'0') as u64)
                    });
                    self.int(n)
                }
                v => self.int(v.as_int()?),
            },
            // ToString: up to a zero, at most so many.
            0x9c => {
                let most = self.number(f, code)? as usize;
                let b = v.as_buf(self.wide)?;
                let text = b.iter().take(most).take_while(|&&b| b != 0);
                Value::Str(text.map(|&b| b as char).collect())
            }
            // Mid
            _ => {
                let at = self.number(f, code)? as usize;
                let len = self.number(f, code)? as usize;
                match v {
                    Value::Str(s) => Value::Str(s.chars().skip(at).take(len).collect()),
                    v => {
                        let b = v.as_buf(self.wide)?;
                        Value::Buf(b.into_iter().skip(at).take(len).collect())
                    }
                }
            }
        };
        self.put(f, code, v)
    }

    /// Match: the first element of a package that two comparisons hold for.
    #[inline(never)]
    fn match_in(&mut self, f: &mut Frame, code: &mut Code) -> Res<Value> {
        let Value::Pkg(l) = self.operand(f, code)? else {
            return Err(Error::Type);
        };
        let first = (code.byte()?, self.number(f, code)?);
        let second = (code.byte()?, self.number(f, code)?);
        let from = self.number(f, code)? as usize;
        let holds = |v: u64, (how, than): (u8, u64)| match how {
            0 => true,
            1 => v == than,
            2 => v <= than,
            3 => v < than,
            4 => v >= than,
            _ => v > than,
        };
        for (i, v) in l.iter().enumerate().skip(from) {
            let v = match v {
                Value::Ref(p) => self.fetch(f, p)?,
                v => v.clone(),
            };
            if v.as_int()
                .is_ok_and(|v| holds(v, first) && holds(v, second))
            {
                return Ok(Value::Int(i as u64));
            }
        }
        Ok(self.int(!0))
    }
}
