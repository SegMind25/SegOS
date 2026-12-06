//! System V message queues (`msgget`, `msgsnd`, `msgrcv`, `msgctl`).
//!
//! Senders wait while the queue is full (in bytes, or in messages: a
//! queue holds at most `qbytes` of either); receivers wait for a message
//! of the type they ask for. Both sleep on the queue's wait queue and
//! look again whenever it changes, or fail with EIDRM once it is removed.

use super::{Caller, IpcPerm, Object, Perm, Table};
use crate::abi::{Errno, KResult, Pod};
use crate::proc::ns::IpcNs;
use crate::sync::SpinLock;
use crate::task::wait::WaitQueue;
use alloc::collections::VecDeque;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};

/// Linux's defaults (`/proc/sys/kernel/msg*`).
pub const MSGMAX: u64 = 8192;
pub const MSGMNB: u64 = 16384;
pub const MSGMNI: u32 = 32000;

pub const MSG_NOERROR: u32 = 0o10000;
pub const MSG_EXCEPT: u32 = 0o20000;
pub const MSG_COPY: u32 = 0o40000;

pub struct Message {
    pub mtype: i64,
    pub data: Vec<u8>,
}

pub struct QueueState {
    pub perm: Perm,
    pub stime: i64,
    pub rtime: i64,
    pub ctime: i64,
    pub msgs: VecDeque<Message>,
    pub cbytes: u64,
    pub qbytes: u64,
    pub lspid: u32,
    pub lrpid: u32,
    pub removed: bool,
}

pub struct Queue {
    pub id: i32,
    pub state: SpinLock<QueueState>,
    generation: AtomicU64,
    wait: WaitQueue,
}

impl Object for Queue {
    fn id(&self) -> i32 {
        self.id
    }
    fn perm(&self) -> Perm {
        self.state.lock().perm
    }
}

impl Queue {
    fn changed(&self) {
        self.generation.fetch_add(1, Ordering::SeqCst);
        self.wait.wake_all();
    }

    /// Sleeps until the queue changes; EINTR on a signal (message calls
    /// are never restarted).
    fn wait_change(&self, seen: u64) -> KResult<()> {
        self.wait
            .wait_interruptible(|| self.generation.load(Ordering::SeqCst) != seen)
            .map_err(|_| Errno::EINTR)
    }

    pub fn send(&self, mtype: i64, data: Vec<u8>, flags: u32, pid: u32) -> KResult<()> {
        loop {
            let mut st = self.state.lock();
            if st.removed {
                return Err(Errno::EIDRM);
            }
            let len = data.len() as u64;
            if len + st.cbytes <= st.qbytes && (st.msgs.len() as u64) < st.qbytes {
                st.cbytes += len;
                st.msgs.push_back(Message { mtype, data });
                st.lspid = pid;
                st.stime = super::now_secs();
                drop(st);
                self.changed();
                return Ok(());
            }
            if flags & super::IPC_NOWAIT != 0 {
                return Err(Errno::EAGAIN);
            }
            let seen = self.generation.load(Ordering::SeqCst);
            drop(st);
            self.wait_change(seen)?;
        }
    }

    /// The position of the message `msgrcv` with `msgtyp` takes.
    fn pick(msgs: &VecDeque<Message>, msgtyp: i64, flags: u32) -> Option<usize> {
        if msgtyp == 0 {
            return (!msgs.is_empty()).then_some(0);
        }
        if msgtyp > 0 {
            let except = flags & MSG_EXCEPT != 0;
            return msgs.iter().position(|m| (m.mtype == msgtyp) != except);
        }
        // The first of the lowest types at or below |msgtyp|.
        let limit = msgtyp.unsigned_abs();
        let mut best: Option<usize> = None;
        for (i, m) in msgs.iter().enumerate() {
            if (m.mtype as u64) <= limit && best.is_none_or(|b| m.mtype < msgs[b].mtype) {
                best = Some(i);
            }
        }
        best
    }

    /// `msgrcv`: a message (its type and at most `max` bytes of it).
    pub fn receive(&self, max: usize, msgtyp: i64, flags: u32, pid: u32) -> KResult<Message> {
        loop {
            let mut st = self.state.lock();
            if st.removed {
                return Err(Errno::EIDRM);
            }
            let found = if flags & MSG_COPY != 0 {
                // msgtyp is a position; the message stays.
                (msgtyp >= 0 && (msgtyp as usize) < st.msgs.len()).then_some(msgtyp as usize)
            } else {
                Self::pick(&st.msgs, msgtyp, flags)
            };
            if let Some(i) = found {
                let len = st.msgs[i].data.len();
                if len > max && flags & MSG_NOERROR == 0 {
                    return Err(Errno::E2BIG);
                }
                if flags & MSG_COPY != 0 {
                    let m = &st.msgs[i];
                    return Ok(Message {
                        mtype: m.mtype,
                        data: m.data[..len.min(max)].to_vec(),
                    });
                }
                let mut m = st.msgs.remove(i).unwrap();
                st.cbytes -= len as u64;
                st.lrpid = pid;
                st.rtime = super::now_secs();
                drop(st);
                self.changed();
                m.data.truncate(max);
                return Ok(m);
            }
            if flags & super::IPC_NOWAIT != 0 {
                return Err(Errno::ENOMSG);
            }
            let seen = self.generation.load(Ordering::SeqCst);
            drop(st);
            self.wait_change(seen)?;
        }
    }

    fn mark_removed(&self) {
        self.state.lock().removed = true;
        self.changed();
    }

    /// IPC_SET may change how much the queue holds: senders may fit now.
    pub fn set_qbytes(&self, qbytes: u64) {
        self.state.lock().qbytes = qbytes;
        self.changed();
    }
}

pub struct MsgTable {
    t: Table<Queue>,
}

impl Default for MsgTable {
    fn default() -> Self {
        Self::new()
    }
}

impl MsgTable {
    pub const fn new() -> Self {
        Self {
            t: Table::new(MSGMNI),
        }
    }

    pub fn get(&mut self, ns: &IpcNs, caller: &Caller, key: i32, flags: u32) -> KResult<i32> {
        if let Some(id) = self.t.lookup(ns, caller, key, flags, |_| Ok(()))? {
            return Ok(id);
        }
        let slot = self.t.slot()?;
        let q = Arc::new(Queue {
            id: slot.id,
            state: SpinLock::new(QueueState {
                perm: Perm::new(key, flags, slot.seq),
                stime: 0,
                rtime: 0,
                ctime: super::now_secs(),
                msgs: VecDeque::new(),
                cbytes: 0,
                qbytes: MSGMNB,
                lspid: 0,
                lrpid: 0,
                removed: false,
            }),
            generation: AtomicU64::new(0),
            wait: WaitQueue::new(),
        });
        self.t.insert(slot, q);
        Ok(slot.id)
    }

    pub fn find(&self, id: i32) -> KResult<Arc<Queue>> {
        self.t.find(id)
    }

    pub fn remove(&mut self, q: &Arc<Queue>) {
        self.t.remove(q.id);
        q.mark_removed();
    }

    pub fn max_index(&self) -> u32 {
        self.t.max_index()
    }

    pub fn at_index(&self, index: u32) -> KResult<Arc<Queue>> {
        self.t.at_index(index)
    }

    /// Queues in use, messages and bytes in them (MSG_INFO).
    pub fn usage(&self) -> (u32, u64, u64) {
        let qs = self.t.objects();
        let (mut msgs, mut bytes) = (0, 0);
        for q in &qs {
            let st = q.state.lock();
            msgs += st.msgs.len() as u64;
            bytes += st.cbytes;
        }
        (qs.len() as u32, msgs, bytes)
    }

    pub fn queues(&self) -> Vec<Arc<Queue>> {
        self.t.objects()
    }
}

/// `struct msqid64_ds` (x86-64).
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct MsqidDs {
    pub perm: IpcPerm,
    pub stime: i64,
    pub rtime: i64,
    pub ctime: i64,
    pub cbytes: u64,
    pub qnum: u64,
    pub qbytes: u64,
    pub lspid: i32,
    pub lrpid: i32,
    pub unused4: u64,
    pub unused5: u64,
}

/// `struct msginfo`: IPC_INFO and MSG_INFO.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct MsgInfo {
    pub msgpool: i32,
    pub msgmap: i32,
    pub msgmax: i32,
    pub msgmnb: i32,
    pub msgmni: i32,
    pub msgssz: i32,
    pub msgtql: i32,
    pub msgseg: u16,
    pub pad: u16,
}

unsafe impl Pod for MsqidDs {}
unsafe impl Pod for MsgInfo {}

const _: () = assert!(size_of::<MsqidDs>() == 120);
const _: () = assert!(size_of::<MsgInfo>() == 32);

pub fn stat(q: &Queue, caller: &Caller, pid_ns: &crate::proc::ns::PidNs) -> MsqidDs {
    let st = q.state.lock();
    MsqidDs {
        perm: st.perm.to_user(caller),
        stime: st.stime,
        rtime: st.rtime,
        ctime: st.ctime,
        cbytes: st.cbytes,
        qnum: st.msgs.len() as u64,
        qbytes: st.qbytes,
        lspid: pid_ns.nr(st.lspid) as i32,
        lrpid: pid_ns.nr(st.lrpid) as i32,
        ..Default::default()
    }
}

/// IPC_INFO's limits; MSG_INFO puts usage in three of the fields.
pub fn info(usage: Option<(u32, u64, u64)>) -> MsgInfo {
    let mut i = MsgInfo {
        msgpool: (MSGMNI as u64 * MSGMNB / 1024) as i32,
        msgmap: MSGMNB as i32,
        msgmax: MSGMAX as i32,
        msgmnb: MSGMNB as i32,
        msgmni: MSGMNI as i32,
        msgssz: 16,
        msgtql: MSGMNB as i32,
        msgseg: 0xffff,
        pad: 0,
    };
    if let Some((queues, msgs, bytes)) = usage {
        i.msgpool = queues as i32;
        i.msgmap = msgs as i32;
        i.msgtql = bytes as i32;
    }
    i
}

#[cfg(feature = "ktest")]
pub(crate) mod tests {
    use super::super::shm::tests::caller;
    use super::super::{IPC_CREAT, IPC_NOWAIT};
    use super::*;
    use crate::proc::ns::UserNs;

    /// Type selection (0, a type, MSG_EXCEPT, the lowest at or below),
    /// E2BIG and MSG_NOERROR, a full queue, MSG_COPY.
    pub(crate) fn msg_types_and_limits() {
        let ns = IpcNs::new(&UserNs::initial());
        let c = caller();
        let id = ns.msg.lock().get(&ns, &c, 0, IPC_CREAT | 0o600).unwrap();
        let q = ns.msg.lock().find(id).unwrap();
        for (t, d) in [(3, b"three"), (1, b"one!!"), (2, b"two!!")] {
            q.send(t, d.to_vec(), 0, 1).unwrap();
        }
        let r = |typ, flags| q.receive(64, typ, flags | IPC_NOWAIT, 1);
        assert_eq!(r(5, 0).err(), Some(Errno::ENOMSG));
        assert_eq!(r(1, MSG_COPY).unwrap().mtype, 1);
        assert_eq!(r(-2, 0).unwrap().mtype, 1);
        assert_eq!(r(2, MSG_EXCEPT).unwrap().mtype, 3);
        assert_eq!(q.receive(2, 0, IPC_NOWAIT, 1).err(), Some(Errno::E2BIG));
        let m = q.receive(2, 0, IPC_NOWAIT | MSG_NOERROR, 1).unwrap();
        assert_eq!((m.mtype, &m.data[..]), (2, &b"tw"[..]));
        assert_eq!(r(0, 0).err(), Some(Errno::ENOMSG));
        // Full: qbytes bytes at most.
        q.send(1, alloc::vec![0; MSGMNB as usize], 0, 1).unwrap();
        assert_eq!(q.send(1, alloc::vec![0], IPC_NOWAIT, 1), Err(Errno::EAGAIN));
    }
}
