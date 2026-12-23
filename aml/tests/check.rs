use aml::{Aml, Error, Hardware, Res, Value};

const TABLE: &[u8] = include_bytes!("check.aml");

/// Memory, and an embedded controller's.
struct Fake {
    memory: [u8; 0x40],
    ec: [u8; 256],
    slept: u64,
}

impl Hardware for Fake {
    fn read(&mut self, space: u8, addr: u64, bytes: u8) -> Res<u64> {
        let from: &[u8] = match space {
            0 => &self.memory[addr as usize - 0x1000..],
            3 => &self.ec[addr as usize..],
            _ => return Err(Error::Hardware),
        };
        // The pair of registers at 0x20 and 0x21.
        if space == 0 && addr == 0x1021 {
            return Ok(0x80 + self.memory[0x20] as u64);
        }
        let read = from[..bytes as usize].iter().rev();
        Ok(read.fold(0, |n, &b| n << 8 | b as u64))
    }
    fn write(&mut self, space: u8, addr: u64, bytes: u8, value: u64) -> Res<()> {
        assert_eq!(space, 0);
        let at = addr as usize - 0x1000;
        self.memory[at..at + bytes as usize]
            .copy_from_slice(&value.to_le_bytes()[..bytes as usize]);
        Ok(())
    }
    fn sleep_ms(&mut self, ms: u64) {
        self.slept += ms;
    }
}

fn loaded() -> Aml<Fake> {
    let mut a = Aml::new(Fake {
        memory: [0; 0x40],
        ec: [0; 256],
        slept: 0,
    });
    a.load(TABLE).unwrap();
    a
}

#[test]
fn as_acpica_has_it() {
    let mut a = loaded();
    assert_eq!(a.eval("\\TEST", &[]), Ok(Value::Int(0)));
    // Nothing a method made is left: it runs again.
    assert_eq!(a.eval("\\TEST", &[]).map(|_| ()), Ok(()));
    let sum = a.eval("\\ADDS", &[Value::Int(40), Value::Int(2)]);
    assert_eq!(sum, Ok(Value::Int(42)));
    let osi = |s: &str| [Value::Str(s.into())];
    assert_eq!(a.eval("\\_OSI", &osi("Windows 2015")), Ok(Value::Int(!0)));
    assert_eq!(a.eval("\\_OSI", &osi("Linux")), Ok(Value::Int(0)));
}

#[test]
fn registers() {
    let mut a = loaded();
    assert_eq!(a.eval("\\REGS", &[]), Ok(Value::Int(0)));
    // LOW4 and HIG4, SPAN over a byte's end, WORD, and BIGF from byte 5.
    assert_eq!(a.hw.memory[..7], [0x5a, 0xcd, 0x0b, 0x34, 0x12, 1, 2]);
    // Through a pair of registers.
    assert_eq!(a.eval("\\IDXA", &[]), Ok(Value::Int(0x83)));
    assert_eq!(a.eval("\\IDXB", &[]), Ok(Value::Int(0x8584)));
}

#[test]
fn batteries() {
    let mut a = loaded();
    a.hw.ec[0x10..0x17].copy_from_slice(&[0xe8, 3, 0xf4, 1, 0xd0, 0x39, 1]);
    assert_eq!(a.devices("PNP0C0A"), ["\\_SB_.BAT0"]);
    assert_eq!(a.devices("PNP0C09"), ["\\_SB_.EC0_"]);
    assert_eq!(a.eval("\\_SB_.AC__._PSR", &[]), Ok(Value::Int(1)));
    let (three, one) = (Value::Int(3), Value::Int(1));
    a.eval("\\_SB_.EC0_._REG", &[three, one]).unwrap();
    assert_eq!(a.eval("\\_SB_.BAT0._STA", &[]), Ok(Value::Int(0x1f)));
    let now = [1, 500, 1000, 14800].map(Value::Int).to_vec();
    assert_eq!(a.eval("\\_SB_.BAT0._BST", &[]), Ok(Value::Pkg(now)));
    let Ok(Value::Pkg(info)) = a.eval("\\_SB_.BAT0._BIF", &[]) else {
        panic!()
    };
    // (A name in a package: its value.)
    assert_eq!(
        (&info[2], &info[9]),
        (&Value::Int(4000), &Value::Str("SEG1".into()))
    );
}

/// On a stack as small as the kernel's.
#[test]
fn runaways_end() {
    let run = || {
        let mut a = loaded();
        for m in ["\\LOOP", "\\DEEP"] {
            assert_eq!(a.eval(m, &[]), Err(Error::Runaway));
        }
        assert_eq!(a.eval("\\NUM_", &[]), Ok(Value::Int(5)));
    };
    let t = std::thread::Builder::new().stack_size(48 << 10).spawn(run);
    t.unwrap().join().unwrap();
}

/// Damaged tables are refused or half understood, and never more.
#[test]
fn damaged_tables() {
    let mut seed = 1u32;
    let mut next = || {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (seed >> 8) as usize
    };
    for round in 0..3000 {
        let mut t = TABLE.to_vec();
        for _ in 0..1 + round % 6 {
            let i = 36 + next() % (t.len() - 36);
            t[i] = next() as u8;
        }
        t.truncate(36 + next() % (2 * t.len()));
        let mut a = Aml::new(Nothing);
        let _ = a.load(&t);
        for m in ["\\TEST", "\\REGS", "\\_SB_.BAT0._BST"] {
            let _ = a.eval(m, &[]);
        }
        let _ = a.devices("PNP0C0A");
    }
}

struct Nothing;

impl Hardware for Nothing {
    fn read(&mut self, _: u8, _: u64, _: u8) -> Res<u64> {
        Ok(0)
    }
    fn write(&mut self, _: u8, _: u64, _: u8, _: u64) -> Res<()> {
        Ok(())
    }
    fn sleep_ms(&mut self, _: u64) {}
}
