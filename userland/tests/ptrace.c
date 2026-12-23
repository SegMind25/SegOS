/*
 * Phase 9 conformance test: ptrace, as debuggers and strace use it.
 * PTRACE_TRACEME and the first SIGSTOP; system call stops with
 * TRACESYSGOOD (registers at entry, a changed call, a skipped call with
 * the result the tracer chose); PEEKDATA and POKEDATA; signals the
 * tracer sees first, drops or passes on (GETSIGINFO); int3 and single
 * steps; PTRACE_O_TRACEFORK and TRACEEXEC, also for
 * children that exit at once; TRACEEXIT; PTRACE_ATTACH and
 * DETACH of a running process, TracerPid; PTRACE_SEIZE and INTERRUPT.
 * `cargo xtask test` runs it on Linux and on SegOS; both must print
 * exactly ptrace.expected and exit with 0.
 */
#define _GNU_SOURCE
#include <errno.h>
#include <signal.h>
#include <stddef.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ptrace.h>
#include <sys/syscall.h>
#include <sys/user.h>
#include <sys/wait.h>
#include <unistd.h>

static int failures;

#define CHECK(cond)                                                        \
	do {                                                               \
		errno = 0;                                                 \
		if (cond) {                                                \
			printf("ok   %s\n", #cond);                        \
		} else {                                                   \
			printf("FAIL %s (line %d, errno %d)\n", #cond,     \
			       __LINE__, errno);                           \
			failures++;                                        \
		}                                                          \
		fflush(stdout);                                            \
	} while (0)

#ifndef PTRACE_EVENT_STOP
#define PTRACE_EVENT_STOP 128
#endif

static long pt(int req, pid_t pid, unsigned long addr, unsigned long data)
{
	return ptrace(req, pid, (void *)addr, (void *)data);
}

/* Waits for pid; returns its status. */
static int wait_for(pid_t pid)
{
	int st = 0;
	if (waitpid(pid, &st, __WALL) != pid)
		return -1;
	return st;
}

/* Resumes pid with PTRACE_SYSCALL until a syscall-entry stop for nr;
 * returns 1 when found, 0 if the child ended first. */
static int to_syscall(pid_t pid, long nr, int *entry)
{
	for (;;) {
		if (pt(PTRACE_SYSCALL, pid, 0, 0) != 0)
			return 0;
		int st = wait_for(pid);
		if (!WIFSTOPPED(st))
			return 0;
		if (WSTOPSIG(st) != (SIGTRAP | 0x80))
			continue;
		*entry = !*entry;
		struct user_regs_struct r;
		pt(PTRACE_GETREGS, pid, 0, (unsigned long)&r);
		if (*entry && (long)r.orig_rax == nr)
			return 1;
	}
}

static volatile long secret = 1234;
static volatile int usr1_seen;

static void on_usr1(int sig)
{
	(void)sig;
	usr1_seen++;
}

/* The traced child of the first part: what it sees ends up in its exit
 * status. */
static void traced_child(void)
{
	pt(PTRACE_TRACEME, 0, 0, 0);
	raise(SIGSTOP);
	int code = 0;
	/* The tracer turns getppid into getpid. */
	if (syscall(SYS_getppid) == getpid())
		code |= 1;
	/* The tracer skips this write and makes it return 42. */
	if (syscall(SYS_write, 1, "never\n", 6) == 42)
		code |= 2;
	/* The tracer changed the variable. */
	if (secret == 5678)
		code |= 4;
	signal(SIGUSR1, on_usr1);
	raise(SIGUSR1); /* dropped by the tracer */
	raise(SIGUSR1); /* passed on */
	if (usr1_seen == 1)
		code |= 8;
	_exit(code);
}

static void part_syscalls(void)
{
	pid_t pid = fork();
	if (pid == 0)
		traced_child();
	int st = wait_for(pid);
	CHECK(WIFSTOPPED(st) && WSTOPSIG(st) == SIGSTOP);
	CHECK(pt(PTRACE_SETOPTIONS, pid, 0,
		 PTRACE_O_TRACESYSGOOD | PTRACE_O_TRACEEXIT) == 0);

	int entry = 0;
	struct user_regs_struct r;
	CHECK(to_syscall(pid, SYS_getppid, &entry));
	pt(PTRACE_GETREGS, pid, 0, (unsigned long)&r);
	CHECK((long)r.rax == -ENOSYS);
	CHECK(pt(PTRACE_PEEKUSER, pid,
		 offsetof(struct user_regs_struct, orig_rax), 0) == SYS_getppid);
	r.orig_rax = SYS_getpid;
	CHECK(pt(PTRACE_SETREGS, pid, 0, (unsigned long)&r) == 0);
	/* Its exit stop shows the new call's result. */
	CHECK(pt(PTRACE_SYSCALL, pid, 0, 0) == 0);
	st = wait_for(pid);
	CHECK(WIFSTOPPED(st) && WSTOPSIG(st) == (SIGTRAP | 0x80));
	entry = 0;
	pt(PTRACE_GETREGS, pid, 0, (unsigned long)&r);
	CHECK((long)r.rax == pid);

	CHECK(to_syscall(pid, SYS_write, &entry));
	pt(PTRACE_GETREGS, pid, 0, (unsigned long)&r);
	CHECK(r.rdi == 1 && r.rdx == 6);
	r.orig_rax = -1;
	CHECK(pt(PTRACE_SETREGS, pid, 0, (unsigned long)&r) == 0);
	CHECK(pt(PTRACE_SYSCALL, pid, 0, 0) == 0);
	st = wait_for(pid);
	entry = 0;
	CHECK(WIFSTOPPED(st) && WSTOPSIG(st) == (SIGTRAP | 0x80));
	pt(PTRACE_GETREGS, pid, 0, (unsigned long)&r);
	CHECK((long)r.rax == -ENOSYS);
	r.rax = 42;
	CHECK(pt(PTRACE_SETREGS, pid, 0, (unsigned long)&r) == 0);

	/* The child's memory, at the same address as ours (fork). */
	errno = 0;
	long v = pt(PTRACE_PEEKDATA, pid, (unsigned long)&secret, 0);
	CHECK(v == 1234 && errno == 0);
	CHECK(pt(PTRACE_POKEDATA, pid, (unsigned long)&secret, 5678) == 0);
	CHECK(pt(PTRACE_PEEKDATA, pid, (unsigned long)&secret, 0) == 5678);
	CHECK(secret == 1234);

	/* Signals: the first SIGUSR1 is dropped, the second passed on. */
	CHECK(pt(PTRACE_CONT, pid, 0, 0) == 0);
	st = wait_for(pid);
	CHECK(WIFSTOPPED(st) && WSTOPSIG(st) == SIGUSR1);
	siginfo_t si;
	CHECK(pt(PTRACE_GETSIGINFO, pid, 0, (unsigned long)&si) == 0);
	CHECK(si.si_signo == SIGUSR1 && si.si_code == SI_TKILL);
	CHECK(pt(PTRACE_CONT, pid, 0, 0) == 0);
	st = wait_for(pid);
	CHECK(WIFSTOPPED(st) && WSTOPSIG(st) == SIGUSR1);
	CHECK(pt(PTRACE_CONT, pid, 0, SIGUSR1) == 0);

	/* PTRACE_EVENT_EXIT, with the exit status as the message. */
	st = wait_for(pid);
	CHECK(WIFSTOPPED(st) && st >> 8 == (SIGTRAP | PTRACE_EVENT_EXIT << 8));
	unsigned long msg = 0;
	CHECK(pt(PTRACE_GETEVENTMSG, pid, 0, (unsigned long)&msg) == 0);
	CHECK(msg == 15 << 8);
	CHECK(pt(PTRACE_CONT, pid, 0, 0) == 0);
	st = wait_for(pid);
	CHECK(WIFEXITED(st) && WEXITSTATUS(st) == 15);
}

/* int3, then three single steps over one-byte instructions. */
static void part_steps(void)
{
	pid_t pid = fork();
	if (pid == 0) {
		pt(PTRACE_TRACEME, 0, 0, 0);
		__asm__ volatile("int3\n nop\n nop\n nop\n");
		_exit(0);
	}
	int st = wait_for(pid);
	CHECK(WIFSTOPPED(st) && WSTOPSIG(st) == SIGTRAP);
	siginfo_t si;
	CHECK(pt(PTRACE_GETSIGINFO, pid, 0, (unsigned long)&si) == 0);
	CHECK(si.si_signo == SIGTRAP && si.si_code == SI_KERNEL);
	struct user_regs_struct r;
	pt(PTRACE_GETREGS, pid, 0, (unsigned long)&r);
	unsigned long at = r.rip;
	/* The byte before is the int3. */
	CHECK((pt(PTRACE_PEEKTEXT, pid, at - 1, 0) & 0xff) == 0xcc);
	CHECK((pt(PTRACE_PEEKTEXT, pid, at, 0) & 0xffffff) == 0x909090);
	int ok = 1;
	for (int i = 1; i <= 3; i++) {
		if (pt(PTRACE_SINGLESTEP, pid, 0, 0) != 0)
			ok = 0;
		st = wait_for(pid);
		if (!WIFSTOPPED(st) || WSTOPSIG(st) != SIGTRAP)
			ok = 0;
		pt(PTRACE_GETREGS, pid, 0, (unsigned long)&r);
		if (r.rip != at + i)
			ok = 0;
	}
	CHECK(ok);
	CHECK(pt(PTRACE_GETSIGINFO, pid, 0, (unsigned long)&si) == 0);
	CHECK(si.si_code == TRAP_TRACE);
	/* A breakpoint written into the code. */
	long word = pt(PTRACE_PEEKTEXT, pid, at + 3, 0);
	CHECK(pt(PTRACE_POKETEXT, pid, at + 3, (word & ~0xffL) | 0xcc) == 0);
	CHECK(pt(PTRACE_CONT, pid, 0, 0) == 0);
	st = wait_for(pid);
	CHECK(WIFSTOPPED(st) && WSTOPSIG(st) == SIGTRAP);
	pt(PTRACE_GETREGS, pid, 0, (unsigned long)&r);
	CHECK(r.rip == at + 4);
	CHECK(pt(PTRACE_KILL, pid, 0, 0) == 0);
	st = wait_for(pid);
	CHECK(WIFSIGNALED(st) && WTERMSIG(st) == SIGKILL);
}

/* PTRACE_O_TRACEFORK and TRACEEXEC. */
static void part_fork_exec(void)
{
	pid_t pid = fork();
	if (pid == 0) {
		pt(PTRACE_TRACEME, 0, 0, 0);
		raise(SIGSTOP);
		pid_t g = fork();
		if (g == 0)
			_exit(7);
		int s;
		waitpid(g, &s, 0);
		execl("/proc/self/exe", "ptrace-exec", (char *)0);
		_exit(99);
	}
	int st = wait_for(pid);
	CHECK(WIFSTOPPED(st) && WSTOPSIG(st) == SIGSTOP);
	CHECK(pt(PTRACE_SETOPTIONS, pid, 0,
		 PTRACE_O_TRACEFORK | PTRACE_O_TRACEEXEC) == 0);
	CHECK(pt(PTRACE_CONT, pid, 0, 0) == 0);
	st = wait_for(pid);
	CHECK(WIFSTOPPED(st) && st >> 8 == (SIGTRAP | PTRACE_EVENT_FORK << 8));
	unsigned long g = 0;
	CHECK(pt(PTRACE_GETEVENTMSG, pid, 0, (unsigned long)&g) == 0);
	/* The new child is traced too, and starts stopped. */
	st = wait_for(g);
	CHECK(WIFSTOPPED(st) && WSTOPSIG(st) == SIGSTOP);
	CHECK(pt(PTRACE_CONT, g, 0, 0) == 0);
	st = wait_for(g);
	CHECK(WIFEXITED(st) && WEXITSTATUS(st) == 7);
	CHECK(pt(PTRACE_CONT, pid, 0, 0) == 0);
	/* The child's own wait for its child gives SIGCHLD to it first. */
	st = wait_for(pid);
	if (WIFSTOPPED(st) && WSTOPSIG(st) == SIGCHLD) {
		pt(PTRACE_CONT, pid, 0, SIGCHLD);
		st = wait_for(pid);
	}
	CHECK(WIFSTOPPED(st) && st >> 8 == (SIGTRAP | PTRACE_EVENT_EXEC << 8));
	unsigned long former = 0;
	CHECK(pt(PTRACE_GETEVENTMSG, pid, 0, (unsigned long)&former) == 0);
	CHECK(former == (unsigned long)pid);
	CHECK(pt(PTRACE_CONT, pid, 0, 0) == 0);
	st = wait_for(pid);
	CHECK(WIFEXITED(st) && WEXITSTATUS(st) == 3);
}

/* A traced fork's child is traced from its first instruction, however
 * short it lives and whichever CPU it starts on: none may be missed. */
static void part_fork_race(void)
{
	pid_t pid = fork();
	if (pid == 0) {
		pt(PTRACE_TRACEME, 0, 0, 0);
		raise(SIGSTOP);
		for (int i = 0; i < 100; i++) {
			pid_t g = fork();
			if (g == 0)
				_exit(7);
			int s;
			waitpid(g, &s, 0);
		}
		_exit(6);
	}
	wait_for(pid);
	pt(PTRACE_SETOPTIONS, pid, 0, PTRACE_O_TRACEFORK);
	pt(PTRACE_CONT, pid, 0, 0);
	int forks = 0, stops = 0, exits = 0, st = 0;
	for (;;) {
		pid_t p = waitpid(-1, &st, __WALL);
		if (p < 0 || (p == pid && !WIFSTOPPED(st)))
			break;
		if (!WIFSTOPPED(st)) {
			exits += WIFEXITED(st) && WEXITSTATUS(st) == 7;
			continue;
		}
		int sig = 0;
		if (p != pid)
			stops += WSTOPSIG(st) == SIGSTOP;
		else if (st >> 8 == (SIGTRAP | PTRACE_EVENT_FORK << 8))
			forks++;
		else
			sig = WSTOPSIG(st);
		pt(PTRACE_CONT, p, 0, sig);
	}
	CHECK(WIFEXITED(st) && WEXITSTATUS(st) == 6);
	CHECK(forks == 100 && stops == 100 && exits == 100);
}

static int tracer_pid_of(pid_t pid)
{
	char path[64], line[256];
	snprintf(path, sizeof path, "/proc/%d/status", pid);
	FILE *f = fopen(path, "r");
	int t = -1;
	if (!f)
		return -1;
	while (fgets(line, sizeof line, f))
		if (sscanf(line, "TracerPid: %d", &t) == 1)
			break;
	fclose(f);
	return t;
}

/* PTRACE_ATTACH to a running process, DETACH; SEIZE and INTERRUPT. */
static void part_attach(void)
{
	int pipefd[2];
	pipe(pipefd);
	pid_t pid = fork();
	if (pid == 0) {
		close(pipefd[1]);
		char c;
		/* Blocked in read until the parent closes the pipe. */
		while (read(pipefd[0], &c, 1) > 0)
			;
		_exit(5);
	}
	close(pipefd[0]);
	usleep(100000);
	CHECK(tracer_pid_of(pid) == 0);
	CHECK(pt(PTRACE_ATTACH, pid, 0, 0) == 0);
	CHECK(pt(PTRACE_ATTACH, pid, 0, 0) == -1 && errno == EPERM);
	int st = wait_for(pid);
	CHECK(WIFSTOPPED(st) && WSTOPSIG(st) == SIGSTOP);
	CHECK(tracer_pid_of(pid) == getpid());
	struct user_regs_struct r;
	CHECK(pt(PTRACE_GETREGS, pid, 0, (unsigned long)&r) == 0);
	CHECK(r.orig_rax == SYS_read);
	CHECK(pt(PTRACE_DETACH, pid, 0, 0) == 0);
	CHECK(tracer_pid_of(pid) == 0);
	CHECK(pt(PTRACE_GETREGS, pid, 0, (unsigned long)&r) == -1 &&
	      errno == ESRCH);

	CHECK(pt(PTRACE_SEIZE, pid, 0, PTRACE_O_TRACEEXIT) == 0);
	CHECK(pt(PTRACE_GETREGS, pid, 0, (unsigned long)&r) == -1 &&
	      errno == ESRCH);
	CHECK(pt(PTRACE_INTERRUPT, pid, 0, 0) == 0);
	st = wait_for(pid);
	CHECK(WIFSTOPPED(st) && st >> 8 == (SIGTRAP | PTRACE_EVENT_STOP << 8));
	CHECK(pt(PTRACE_CONT, pid, 0, 0) == 0);
	close(pipefd[1]);
	st = wait_for(pid);
	CHECK(WIFSTOPPED(st) && st >> 8 == (SIGTRAP | PTRACE_EVENT_EXIT << 8));
	CHECK(pt(PTRACE_CONT, pid, 0, 0) == 0);
	st = wait_for(pid);
	CHECK(WIFEXITED(st) && WEXITSTATUS(st) == 5);
}

/* The child of a seized process starts in PTRACE_EVENT_STOP, not in a
 * group-stop. */
static void part_seize_fork(void)
{
	int pipefd[2];
	pipe(pipefd);
	pid_t pid = fork();
	if (pid == 0) {
		char c;
		read(pipefd[0], &c, 1);
		pid_t child = fork();
		if (child == 0)
			_exit(6);
		int st;
		waitpid(child, &st, 0);
		_exit(WEXITSTATUS(st));
	}
	CHECK(pt(PTRACE_SEIZE, pid, 0, PTRACE_O_TRACEFORK) == 0);
	write(pipefd[1], "x", 1);
	int st = wait_for(pid);
	CHECK(WIFSTOPPED(st) && st >> 8 == (SIGTRAP | PTRACE_EVENT_FORK << 8));
	unsigned long child = 0;
	CHECK(pt(PTRACE_GETEVENTMSG, pid, 0, (unsigned long)&child) == 0);
	st = wait_for(child);
	CHECK(WIFSTOPPED(st) && st >> 8 == (SIGTRAP | PTRACE_EVENT_STOP << 8));
	CHECK(pt(PTRACE_CONT, child, 0, 0) == 0);
	st = wait_for(child);
	CHECK(WIFEXITED(st) && WEXITSTATUS(st) == 6);
	CHECK(pt(PTRACE_CONT, pid, 0, 0) == 0);
	do {
		st = wait_for(pid);
		if (WIFSTOPPED(st))
			CHECK(WSTOPSIG(st) == SIGCHLD &&
			      pt(PTRACE_CONT, pid, 0, SIGCHLD) == 0);
	} while (WIFSTOPPED(st));
	CHECK(WIFEXITED(st) && WEXITSTATUS(st) == 6);
	close(pipefd[0]);
	close(pipefd[1]);
}

int main(int argc, char **argv)
{
	(void)argc;
	if (strcmp(argv[0], "ptrace-exec") == 0)
		return 3;
	setvbuf(stdout, NULL, _IONBF, 0);
	part_syscalls();
	part_steps();
	part_fork_exec();
	part_fork_race();
	part_attach();
	part_seize_fork();
	CHECK(pt(PTRACE_GETREGS, 999999, 0, 0) == -1 && errno == ESRCH);
	printf("%s\n", failures ? "FAILED" : "PASSED");
	return failures != 0;
}
