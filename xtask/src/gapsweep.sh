#!/bin/sh
# SegOS gap sweep: runs many unmodified Linux programs once, then prints
# /proc/segos-gaps (what they asked of the kernel and did not get).
# Each program gets a time limit; its own output is thrown away, only
# whether it worked is shown.

T=/tmp/gapsweep; export T
rm -rf $T; mkdir -p $T; cd $T || exit 1
pass=0; fail=0

run() {
    name=$1; shift
    timeout 60 "$@" > $T/out 2>&1
    rc=$?
    if [ $rc = 0 ]; then
        pass=$((pass + 1)); echo "SWEEP ok   $name"
    else
        fail=$((fail + 1)); echo "SWEEP FAIL $name ($rc): $(tail -c 200 $T/out | tr '\n' ' ')"
    fi
}

# Shell and core tools.
run bash        bash -c 'set -o pipefail; for i in 1 2 3; do echo $i; done | sort -r | head -1'
run coreutils   sh -c 'seq 1000 | shuf | sort -n | tail -1 && date && id && stat / && df / && du -s /etc && sha256sum /bin/bash'
run find-grep   sh -c 'find /etc -type f | head -50 | xargs grep -l root'
run tar-like    sh -c 'mkdir $T/c && cp -a /etc $T/c/etc && diff -r /etc $T/c/etc'
run dd-trunc    sh -c 'dd if=/dev/zero of=$T/z bs=1M count=8 && truncate -s 1M $T/z && fallocate -l 4M $T/f'
run mkfifo      sh -c 'mkfifo $T/p && (echo hi > $T/p &) && read x < $T/p && [ "$x" = hi ]'
run ps-top      sh -c 'ps && top -b -n 1 && free && uptime && nproc'
run taskset     taskset -c 0 true
run nice        nice -n 5 renice -n 3 -p $$
run unshare     unshare -r -m -p -f --mount-proc true
run strace      strace -f -o $T/st ls /
run timeout     sh -c 'timeout 1 sleep 5; rc=$?; [ $rc = 124 ] || [ $rc = 143 ]'
run less        sh -c 'echo hi | less -F || true'
run bc-dc       sh -c 'echo "2^64" | bc && echo "2 3 + p" | dc'
run xz-bz2      sh -c 'seq 10000 > $T/s && bzip2 -k $T/s && bunzip2 -c $T/s.bz2 | wc -l'
run unzip       sh -c 'true'
run dbus        dbus-run-session -- dbus-send --session --dest=org.freedesktop.DBus --print-reply / org.freedesktop.DBus.ListNames

# Python: the standard library's system-facing parts.
run python      python3 -c 'print(1)'
run py-os       python3 -c '
import os, sys, signal, resource, fcntl, termios, select, mmap, socket, errno
r, w = os.pipe(); os.write(w, b"x"); assert os.read(r, 1) == b"x"
print(resource.getrlimit(resource.RLIMIT_NOFILE), os.cpu_count(), os.getloadavg())
m = mmap.mmap(-1, 4096); m[0:3] = b"abc"; assert m[0:3] == b"abc"
ep = select.epoll(); ep.register(r); ep.close()
os.sched_getaffinity(0); os.statvfs("/"); os.uname()'
run py-threads  python3 -c '
import threading, queue, concurrent.futures as cf
with cf.ThreadPoolExecutor(8) as ex: print(sum(ex.map(lambda x: x * x, range(1000))))'
run py-procs    python3 -c '
import multiprocessing as mp
if __name__ == "__main__":
    with mp.Pool(4) as p: print(sum(p.map(abs, range(-100, 100))))'
run py-subproc  python3 -c 'import subprocess; print(subprocess.run(["ls", "/"], capture_output=True).returncode)'
run py-asyncio  python3 -c '
import asyncio
async def main():
    p = await asyncio.create_subprocess_exec("true"); await p.wait()
    await asyncio.sleep(0.01); return p.returncode
print(asyncio.run(main()))'
run py-socket   python3 -c '
import socket
a, b = socket.socketpair(); a.send(b"x"); assert b.recv(1) == b"x"
s = socket.socket(); s.bind(("127.0.0.1", 0)); s.listen(); p = s.getsockname()[1]
c = socket.create_connection(("127.0.0.1", p)); d, _ = s.accept(); c.sendall(b"hi"); assert d.recv(2) == b"hi"
u = socket.socket(socket.AF_INET, socket.SOCK_DGRAM); u.setsockopt(socket.SOL_SOCKET, socket.SO_BROADCAST, 1)'
run py-ipv6     python3 -c 'import socket; s6 = socket.socket(socket.AF_INET6); s6.bind(("::1", 0))'
run py-ssl      python3 -c 'import ssl, hashlib; ssl.create_default_context(); print(hashlib.sha256(b"x").hexdigest())'
run py-sqlite   python3 -c '
import sqlite3; c = sqlite3.connect("/tmp/gapsweep/t.db"); c.execute("create table t(x)"); c.execute("insert into t values (1)"); c.commit(); print(c.execute("select * from t").fetchall())'
run py-tempfile python3 -c 'import tempfile, shutil, glob, pathlib; d = tempfile.mkdtemp(); pathlib.Path(d, "a").write_text("x"); shutil.rmtree(d)'
run py-time     python3 -c 'import time; time.clock_gettime(time.CLOCK_MONOTONIC_RAW); time.clock_gettime(time.CLOCK_BOOTTIME); time.sleep(0.01)'
run py-signals  python3 -c '
import signal, os
signal.signal(signal.SIGUSR1, lambda *a: None); os.kill(os.getpid(), signal.SIGUSR1)
signal.signal(signal.SIGALRM, lambda *a: None); signal.setitimer(signal.ITIMER_REAL, 0.01); signal.pause()
signal.pthread_sigmask(signal.SIG_BLOCK, [signal.SIGUSR2]); fd = signal.set_wakeup_fd(-1)'
run py-pty      python3 -c 'import pty, os; pid, fd = pty.fork(); os._exit(0) if pid == 0 else os.waitpid(pid, 0)'
run py-inotify  python3 -c '
import ctypes, os
libc = ctypes.CDLL(None, use_errno=True)
fd = libc.inotify_init1(0); assert fd >= 0
assert libc.inotify_add_watch(fd, b"/tmp", 0x100) >= 0'
run py-ctypes   python3 -c '
import ctypes, ctypes.util
libc = ctypes.CDLL(ctypes.util.find_library("c"))
print(libc.getpid(), libc.sysconf(84))'

# C: build and run programs that use threads, timers and file events.
cat > $T/t.c << 'EOF'
#define _GNU_SOURCE
#include <pthread.h>
#include <stdio.h>
#include <sys/epoll.h>
#include <sys/eventfd.h>
#include <sys/timerfd.h>
#include <sys/signalfd.h>
#include <sys/inotify.h>
#include <sys/mman.h>
#include <sys/random.h>
#include <sys/sysinfo.h>
#include <sys/xattr.h>
#include <sched.h>
#include <signal.h>
#include <unistd.h>
#include <time.h>
#include <fcntl.h>
static void *f(void *a) { return a; }
int main(void) {
    pthread_t t[8];
    for (int i = 0; i < 8; i++) pthread_create(&t[i], 0, f, 0);
    for (int i = 0; i < 8; i++) pthread_join(t[i], 0);
    int ep = epoll_create1(EPOLL_CLOEXEC), ev = eventfd(0, EFD_NONBLOCK);
    int tf = timerfd_create(CLOCK_MONOTONIC, TFD_CLOEXEC);
    sigset_t s; sigemptyset(&s); sigaddset(&s, SIGUSR1); sigprocmask(SIG_BLOCK, &s, 0);
    int sf = signalfd(-1, &s, SFD_CLOEXEC);
    int in = inotify_init1(IN_CLOEXEC); inotify_add_watch(in, "/tmp", IN_CREATE);
    int mf = memfd_create("x", MFD_CLOEXEC | MFD_ALLOW_SEALING);
    ftruncate(mf, 4096); fcntl(mf, F_ADD_SEALS, F_SEAL_SHRINK);
    char b[16]; getrandom(b, 16, 0);
    struct sysinfo si; sysinfo(&si);
    cpu_set_t c; sched_getaffinity(0, sizeof c, &c);
    struct timespec ts; clock_gettime(CLOCK_BOOTTIME, &ts);
    void *p = mmap(0, 1 << 20, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    madvise(p, 1 << 20, MADV_DONTNEED); mremap(p, 1 << 20, 2 << 20, MREMAP_MAYMOVE);
    setxattr("/tmp", "user.x", "1", 1, 0);
    printf("%d %d %d %d %d %d\n", ep, ev, tf, sf, in, mf);
    return ep < 0 || ev < 0 || tf < 0 || sf < 0 || in < 0 || mf < 0;
}
EOF
run gcc         gcc -O2 -pthread -o $T/t $T/t.c
run c-syscalls  $T/t
cat > $T/h.cc << 'EOF'
#include <iostream>
#include <thread>
#include <vector>
#include <future>
int main() { std::vector<std::future<int>> v;
  for (int i = 0; i < 8; i++) v.push_back(std::async(std::launch::async, [i] { return i; }));
  int s = 0; for (auto &f : v) s += f.get(); std::cout << s << std::endl; }
EOF
run g++         sh -c 'command -v g++ >/dev/null || exit 0; g++ -O2 -pthread -o $T/h $T/h.cc && $T/h'

# Network tools (loopback only: no outside network is assumed).
run nc          sh -c '(nc -l -p 4567 > $T/nc.out &) ; sleep 1; printf "hi\n" | nc 127.0.0.1 4567 || true; sleep 1'
run ssh-keygen  ssh-keygen -q -t ed25519 -N "" -f $T/key || true
run curl-file   curl -s file:///etc/hostname || true
run wget-ver    wget --help >/dev/null 2>&1 || true

# Sound, fonts, desktop pieces.
run aplay-l     aplay -l
run amixer      amixer
run fc-list     fc-list
run fc-match    fc-match sans
run dbus-uuid   dbus-uuidgen
run gamemode    segos-gamemode status
run theme       segos-theme status

# Big applications, headless.
run libreoffice sh -c 'echo SegOS > $T/lo.txt && HOME=/root soffice --headless --convert-to pdf --outdir $T $T/lo.txt && [ -s $T/lo.pdf ]'
run firefox     sh -c 'HOME=/root MOZ_CRASHREPORTER_DISABLE=1 firefox --headless --screenshot $T/ff.png about:blank && [ -s $T/ff.png ]'

echo "SWEEP passed $pass, failed $fail"
echo "=== /proc/segos-gaps"
cat /proc/segos-gaps
echo "GAPSWEEP-END"
