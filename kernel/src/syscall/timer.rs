//! POSIX timers: the `timer_create` family of system calls.

use super::Ctx;
use crate::abi::{Errno, KResult};
use crate::proc::itimer;

/// `struct sigevent` is 64 bytes; `struct itimerspec` is 32.
pub fn create(ctx: &Ctx, clock: u32, event: u64, timerid: u64) -> KResult<u64> {
    let event = if event == 0 {
        None
    } else {
        Some(ctx.mm().read::<[u64; 8]>(event)?)
    };
    let id = itimer::posix_create(ctx.thread(), clock, event)?;
    ctx.mm().write(timerid, &id)?;
    Ok(0)
}

/// `struct itimerspec`: (interval, value) in ns.
fn read_itimerspec(ctx: &Ctx, at: u64) -> KResult<(u64, u64)> {
    let v: [i64; 4] = ctx.mm().read(at)?;
    if v.iter().any(|&x| x < 0) || v[1] >= 1_000_000_000 || v[3] >= 1_000_000_000 {
        return Err(Errno::EINVAL);
    }
    let ns = |s: i64, n: i64| s as u64 * 1_000_000_000 + n as u64;
    Ok((ns(v[0], v[1]), ns(v[2], v[3])))
}

fn write_itimerspec(ctx: &Ctx, at: u64, (interval, value): (u64, u64)) -> KResult<()> {
    if at == 0 {
        return Ok(());
    }
    let split = |ns: u64| [(ns / 1_000_000_000) as i64, (ns % 1_000_000_000) as i64];
    let (i, v) = (split(interval), split(value));
    ctx.mm().write(at, &[i[0], i[1], v[0], v[1]])
}

pub fn settime(ctx: &Ctx, timerid: u64, flags: u32, new: u64, old: u64) -> KResult<u64> {
    let (interval, value) = read_itimerspec(ctx, new)?;
    // `posix_set` returns (time left, interval); the struct is the other way.
    let (left, interval) = itimer::posix_set(ctx.process(), timerid, flags, value, interval)?;
    write_itimerspec(ctx, old, (interval, left))?;
    Ok(0)
}

pub fn gettime(ctx: &Ctx, timerid: u64, cur: u64) -> KResult<u64> {
    // `posix_get` returns (time left, interval); the struct is the other way.
    let (left, interval) = itimer::posix_get(ctx.process(), timerid)?;
    write_itimerspec(ctx, cur, (interval, left))?;
    Ok(0)
}

pub fn getoverrun(ctx: &Ctx, timerid: u64) -> KResult<u64> {
    Ok(itimer::posix_overrun(ctx.process(), timerid)? as u64)
}

pub fn delete(ctx: &Ctx, timerid: u64) -> KResult<u64> {
    itimer::posix_delete(ctx.process(), timerid).map(|()| 0)
}
