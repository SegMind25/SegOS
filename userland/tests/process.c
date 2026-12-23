/*
 * Phase 3 conformance test: processes, pipes and signals. `cargo xtask
 * test` runs it on Linux and on SegOS; both must print exactly
 * process.expected and exit with 0. No pids or times in the output.
 */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <setjmp.h>
#include <signal.h>
#include <spawn.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/epoll.h>
#include <sys/mman.h>
#include <sys/resource.h>
#include <sys/stat.h>
#include <sys/uio.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

extern char **environ;
static int failures;
static char *self;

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

static int status_of(pid_t p)
{
	int st = -1;
	waitpid(p, &st, 0);
	return st;
}

static void fork_wait(void)
{
	printf("# fork and wait\n");
	fflush(stdout);
	pid_t p = fork();
	if (p == 0)
		_exit(7);
	CHECK(p > 0);
	int st;
	CHECK(waitpid(p, &st, 0) == p);
	CHECK(WIFEXITED(st) && WEXITSTATUS(st) == 7);
	CHECK(waitpid(-1, &st, WNOHANG) == -1 && errno == ECHILD);
	p = fork();
	if (p == 0) {
		usleep(50000);
		_exit(0);
	}
	CHECK(waitpid(p, &st, WNOHANG) == 0);
	CHECK(waitpid(p, &st, 0) == p && WIFEXITED(st));
}

/* waitid: what it reports, and WNOWAIT, which only looks (Go's way to
 * wait for a child: look first, then reap). */
static void wait_id(void)
{
	siginfo_t si;
	int st;
	struct rusage ru;

	printf("# waitid\n");
	fflush(stdout);
	pid_t p = fork();
	if (p == 0)
		_exit(7);
	for (int i = 0; i < 2; i++) {
		memset(&si, 0, sizeof si);
		CHECK(waitid(P_PID, p, &si, WEXITED | WNOWAIT) == 0 && si.si_pid == p);
		CHECK(si.si_signo == SIGCHLD && si.si_code == CLD_EXITED && si.si_status == 7);
	}
	CHECK(waitid(P_PID, p, &si, WSTOPPED | WNOHANG) == -1 && errno == ECHILD);
	CHECK(waitpid(p, &st, 0) == p && WEXITSTATUS(st) == 7);
	CHECK(waitid(P_PID, p, &si, WEXITED | WNOWAIT) == -1 && errno == ECHILD);

	p = fork();
	if (p == 0)
		for (;;)
			pause();
	CHECK(waitid(P_PID, p, &si, WEXITED | WNOHANG) == 0 && si.si_pid == 0);
	kill(p, SIGSTOP);
	CHECK(waitid(P_PID, p, &si, WSTOPPED | WNOWAIT) == 0 && si.si_code == CLD_STOPPED);
	CHECK(waitid(P_PID, p, &si, WSTOPPED) == 0 && si.si_status == SIGSTOP);
	CHECK(waitid(P_PID, p, &si, WSTOPPED | WNOHANG) == 0 && si.si_pid == 0);
	kill(p, SIGCONT);
	CHECK(waitid(P_PID, p, &si, WCONTINUED | WNOWAIT) == 0 && si.si_code == CLD_CONTINUED);
	CHECK(waitid(P_ALL, 0, &si, WCONTINUED) == 0 && si.si_status == SIGCONT);
	kill(p, SIGKILL);
	CHECK(waitid(P_PGID, 0, &si, WEXITED) == 0 && si.si_code == CLD_KILLED && si.si_status == SIGKILL);
	CHECK(waitid(P_PID, 0, &si, WEXITED) == -1 && errno == EINVAL);
	CHECK(waitid(P_ALL, 0, &si, WNOHANG) == -1 && errno == EINVAL);

	/* A child's CPU time, and the sum over those reaped. */
	p = fork();
	if (p == 0) {
		while (clock() < CLOCKS_PER_SEC / 20)
			;
		_exit(0);
	}
	CHECK(wait4(p, &st, 0, &ru) == p);
	CHECK(ru.ru_utime.tv_sec * 1000000 + ru.ru_utime.tv_usec +
	      ru.ru_stime.tv_sec * 1000000 + ru.ru_stime.tv_usec >= 40000);
	CHECK(getrusage(RUSAGE_CHILDREN, &ru) == 0 && ru.ru_utime.tv_usec + ru.ru_stime.tv_usec > 0);
}

static int global = 1;

static void cow(void)
{
	printf("# copy-on-write\n");
	char *heap = malloc(100000);
	memset(heap, 'p', 100000);
	int fds[2];
	CHECK(pipe(fds) == 0);
	fflush(stdout);
	pid_t p = fork();
	if (p == 0) {
		global = 2;
		memset(heap, 'c', 100000);
		char ok = global == 2 && heap[0] == 'c' && heap[99999] == 'c';
		write(fds[1], &ok, 1);
		_exit(0);
	}
	char ok = 0;
	CHECK(read(fds[0], &ok, 1) == 1 && ok == 1);
	status_of(p);
	CHECK(global == 1);
	CHECK(heap[0] == 'p' && heap[99999] == 'p');
	close(fds[0]);
	close(fds[1]);
	free(heap);
}

static void pipes(void)
{
	printf("# pipes\n");
	int fds[2];
	char buf[4096];
	CHECK(pipe(fds) == 0);
	fflush(stdout);
	pid_t p = fork();
	if (p == 0) {
		close(fds[0]);
		for (int i = 0; i < 2000; i++)
			write(fds[1], "0123456789", 10);
		_exit(0);
	}
	close(fds[1]);
	long total = 0;
	ssize_t n;
	while ((n = read(fds[0], buf, sizeof buf)) > 0)
		total += n;
	CHECK(n == 0 && total == 20000);
	status_of(p);
	close(fds[0]);

	CHECK(pipe(fds) == 0);
	close(fds[0]);
	signal(SIGPIPE, SIG_IGN);
	CHECK(write(fds[1], "x", 1) == -1 && errno == EPIPE);
	signal(SIGPIPE, SIG_DFL);
	close(fds[1]);

	CHECK(pipe2(fds, O_NONBLOCK | O_CLOEXEC) == 0);
	CHECK(read(fds[0], buf, 1) == -1 && errno == EAGAIN);
	CHECK(fcntl(fds[0], F_GETFD) == FD_CLOEXEC);
	struct pollfd pf = { fds[0], POLLIN, 0 };
	CHECK(poll(&pf, 1, 0) == 0);
	CHECK(write(fds[1], "y", 1) == 1);
	CHECK(poll(&pf, 1, 1000) == 1 && (pf.revents & POLLIN));
	close(fds[1]);
	CHECK(read(fds[0], buf, 2) == 1 && read(fds[0], buf, 1) == 0);
	CHECK(poll(&pf, 1, 0) == 1 && (pf.revents & POLLHUP));
	close(fds[0]);
}

static volatile sig_atomic_t got;
static void handler(int s)
{
	got = s;
}

static sigjmp_buf jump;
static void on_segv(int s)
{
	siglongjmp(jump, s);
}

/* Blocks in read() on a pipe while a child sends SIGUSR1; returns what
 * read() returned. */
static ssize_t interrupted_read(int restart)
{
	struct sigaction sa = { 0 };
	sa.sa_handler = handler;
	sa.sa_flags = restart ? SA_RESTART : 0;
	sigaction(SIGUSR1, &sa, NULL);
	int fds[2];
	pipe(fds);
	got = 0;
	fflush(stdout);
	pid_t parent = getpid(), p = fork();
	if (p == 0) {
		usleep(100000);
		kill(parent, SIGUSR1);
		usleep(100000);
		write(fds[1], "z", 1);
		_exit(0);
	}
	char c;
	ssize_t r = read(fds[0], &c, 1);
	int e = errno;
	if (r < 0)
		read(fds[0], &c, 1); /* collect the byte */
	status_of(p);
	close(fds[0]);
	close(fds[1]);
	errno = e;
	return r;
}

static void signals(void)
{
	printf("# signals\n");
	struct sigaction sa = { 0 };
	sa.sa_handler = handler;
	sigaction(SIGUSR1, &sa, NULL);
	got = 0;
	CHECK(kill(getpid(), SIGUSR1) == 0 && got == SIGUSR1);

	sigset_t s, old, pend;
	sigemptyset(&s);
	sigaddset(&s, SIGUSR1);
	got = 0;
	sigprocmask(SIG_BLOCK, &s, &old);
	raise(SIGUSR1);
	CHECK(got == 0);
	sigpending(&pend);
	CHECK(sigismember(&pend, SIGUSR1));
	sigprocmask(SIG_SETMASK, &old, NULL);
	CHECK(got == SIGUSR1);

	signal(SIGUSR2, SIG_IGN);
	CHECK(raise(SIGUSR2) == 0);
	signal(SIGUSR2, SIG_DFL);

	ssize_t r = interrupted_read(1);
	CHECK(r == 1 && got == SIGUSR1);
	r = interrupted_read(0);
	int e = errno;
	CHECK(r == -1 && e == EINTR && got == SIGUSR1);

	sa.sa_handler = on_segv;
	sigaction(SIGSEGV, &sa, NULL);
	int *volatile bad = (int *)16;
	int where = sigsetjmp(jump, 1);
	if (where == 0)
		*bad = 1;
	CHECK(where == SIGSEGV);
	signal(SIGSEGV, SIG_DFL);

	fflush(stdout);
	pid_t p = fork();
	if (p == 0) {
		pause();
		_exit(0);
	}
	usleep(20000);
	kill(p, SIGTERM);
	int st = status_of(p);
	CHECK(WIFSIGNALED(st) && WTERMSIG(st) == SIGTERM);

	p = fork();
	if (p == 0) {
		raise(SIGSTOP);
		_exit(3);
	}
	CHECK(waitpid(p, &st, WUNTRACED) == p && WIFSTOPPED(st) && WSTOPSIG(st) == SIGSTOP);
	kill(p, SIGCONT);
	CHECK(waitpid(p, &st, 0) == p && WIFEXITED(st) && WEXITSTATUS(st) == 3);

	got = 0;
	sa.sa_handler = handler;
	sigaction(SIGCHLD, &sa, NULL);
	sigemptyset(&s);
	sigaddset(&s, SIGCHLD);
	sigprocmask(SIG_BLOCK, &s, &old);
	p = fork();
	if (p == 0)
		_exit(0);
	while (!got)
		sigsuspend(&old);
	CHECK(got == SIGCHLD);
	status_of(p);
	sigprocmask(SIG_SETMASK, &old, NULL);
	signal(SIGCHLD, SIG_DFL);
}

static void exec(void)
{
	printf("# exec\n");
	fflush(stdout);
	pid_t p = fork();
	if (p == 0) {
		execl(self, self, "child", NULL);
		_exit(99);
	}
	int st = status_of(p);
	CHECK(WIFEXITED(st) && WEXITSTATUS(st) == 42);
	CHECK(execl("/no/such/program", "x", (char *)NULL) == -1 && errno == ENOENT);

	p = vfork();
	if (p == 0)
		_exit(5);
	st = status_of(p);
	CHECK(WIFEXITED(st) && WEXITSTATUS(st) == 5);

	char *argv[] = { self, "child", NULL };
	CHECK(posix_spawn(&p, self, NULL, NULL, argv, environ) == 0);
	st = status_of(p);
	CHECK(WIFEXITED(st) && WEXITSTATUS(st) == 42);

	int fd = open("/dev/null", O_RDONLY | O_CLOEXEC);
	char num[16];
	snprintf(num, sizeof num, "%d", fd);
	fflush(stdout);
	p = fork();
	if (p == 0) {
		execl(self, self, "closed", num, NULL);
		_exit(99);
	}
	st = status_of(p);
	CHECK(WIFEXITED(st) && WEXITSTATUS(st) == 43);
	close(fd);
}

static void groups(void)
{
	printf("# process groups and sessions\n");
	CHECK(getpgid(0) == getpgrp());
	CHECK(getsid(0) > 0);
	fflush(stdout);
	pid_t p = fork();
	if (p == 0)
		_exit(setpgid(0, 0) == 0 && getpgrp() == getpid() ? 0 : 1);
	CHECK(WEXITSTATUS(status_of(p)) == 0);
	p = fork();
	if (p == 0)
		_exit(setsid() == getpid() && getsid(0) == getpid() ? 0 : 1);
	CHECK(WEXITSTATUS(status_of(p)) == 0);
	CHECK(kill(-getpgrp(), 0) == 0);
	CHECK(kill(999999, 0) == -1 && errno == ESRCH);
}

static void vm_copy(void)
{
	printf("# process_vm_readv and process_vm_writev\n");
	fflush(stdout);
	int addr_pipe[2], go_pipe[2];
	CHECK(pipe(addr_pipe) == 0 && pipe(go_pipe) == 0);
	/* Two pages; the child unmaps the second. */
	char *two = mmap(NULL, 8192, PROT_READ | PROT_WRITE,
			 MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
	CHECK(two != MAP_FAILED);
	memset(two, 'p', 8192);
	pid_t p = fork();
	if (p == 0) {
		munmap(two + 4096, 4096);
		close(addr_pipe[0]);
		close(go_pipe[1]);
		char buf[32] = "vm-secret";
		struct {
			void *addr;
			size_t len;
		} where = {buf, sizeof buf};
		if (write(addr_pipe[1], &where, sizeof where) !=
		    (ssize_t)sizeof where)
			_exit(1);
		char c;
		if (read(go_pipe[0], &c, 1) != 1)
			_exit(2);
		_exit(strcmp(buf, "vm-written") == 0 ? 0 : 3);
	}
	close(addr_pipe[1]);
	close(go_pipe[0]);
	struct {
		void *addr;
		size_t len;
	} where;
	CHECK(read(addr_pipe[0], &where, sizeof where) ==
	      (ssize_t)sizeof where);
	char got[32] = {0};
	struct iovec local = {got, where.len};
	struct iovec remote = {where.addr, where.len};
	CHECK(process_vm_readv(p, &local, 1, &remote, 1, 0) ==
	      (ssize_t)where.len);
	CHECK(strcmp(got, "vm-secret") == 0);

	/* Both vectors are the caller's: this one is at an address the
	 * child has not mapped. */
	struct iovec *vec = mmap(NULL, 4096, PROT_READ | PROT_WRITE,
				 MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
	CHECK(vec != MAP_FAILED);
	vec[0] = remote;
	memset(got, 0, sizeof got);
	CHECK(process_vm_readv(p, &local, 1, vec, 1, 0) ==
	      (ssize_t)where.len);
	CHECK(strcmp(got, "vm-secret") == 0);

	/* A copy that reaches an unmapped page stops there. */
	static char big[8192];
	struct iovec lbig = {big, 200};
	vec[0].iov_base = two + 4096 - 100;
	vec[0].iov_len = 200;
	CHECK(process_vm_readv(p, &lbig, 1, vec, 1, 0) == 100);
	CHECK(big[0] == 'p' && big[99] == 'p' && big[100] == 0);
	vec[0].iov_base = two + 4096;
	CHECK(process_vm_readv(p, &lbig, 1, vec, 1, 0) == -1 &&
	      errno == EFAULT);
	munmap(vec, 4096);
	munmap(two, 8192);

	char msg[] = "vm-written";
	local.iov_base = msg;
	local.iov_len = sizeof msg;
	CHECK(process_vm_writev(p, &local, 1, &remote, 1, 0) ==
	      (ssize_t)sizeof msg);
	CHECK(write(go_pipe[1], "x", 1) == 1);
	int st;
	CHECK(waitpid(p, &st, 0) == p && WIFEXITED(st) && WEXITSTATUS(st) == 0);
	close(addr_pipe[0]);
	close(go_pipe[1]);
	CHECK(process_vm_readv(999999, &local, 1, &remote, 1, 0) == -1 &&
	      errno == ESRCH);
}

static void pidfd(void)
{
	printf("# pidfd\n");
	fflush(stdout);
	int fds[2];
	CHECK(pipe(fds) == 0);
	pid_t p = fork();
	if (p == 0) {
		close(fds[1]);
		char c;
		(void)read(fds[0], &c, 1);
		_exit(0);
	}
	close(fds[0]);
	int fd = syscall(434, p, 0);
	CHECK(fd >= 0);
	struct pollfd q = {fd, POLLIN, 0};
	CHECK(poll(&q, 1, 0) == 0);
	int ep = epoll_create1(0);
	struct epoll_event ev = {.events = EPOLLIN, .data.fd = fd};
	CHECK(epoll_ctl(ep, EPOLL_CTL_ADD, fd, &ev) == 0);
	CHECK(epoll_wait(ep, &ev, 1, 0) == 0);
	CHECK(syscall(424, fd, SIGTERM, 0, 0) == 0);
	int st;
	CHECK(waitpid(p, &st, 0) == p && WIFSIGNALED(st) && WTERMSIG(st) == SIGTERM);
	CHECK(poll(&q, 1, 1000) == 1 && (q.revents & POLLIN));
	CHECK(epoll_wait(ep, &ev, 1, 1000) == 1 && ev.data.fd == fd);
	close(ep);
	close(fd);
	close(fds[1]);
	CHECK(syscall(434, 999999, 0) == -1 && errno == ESRCH);
}

/* Opening a FIFO: each side waits for the other. */
static void fifo(void)
{
	printf("# fifos\n");
	fflush(stdout);
	char name[64], buf[8];
	snprintf(name, sizeof name, "/tmp/process-fifo-%d", getpid());
	CHECK(mkfifo(name, 0600) == 0);
	CHECK(open(name, O_WRONLY | O_NONBLOCK) == -1 && errno == ENXIO);
	int r = open(name, O_RDONLY | O_NONBLOCK);
	CHECK(r >= 0);
	/* No writer yet: end of file, but no hangup. */
	struct pollfd q = {r, POLLIN, 0};
	CHECK(poll(&q, 1, 0) == 0);
	CHECK(read(r, buf, 8) == 0);
	int w = open(name, O_WRONLY | O_NONBLOCK);
	CHECK(w >= 0);
	CHECK(read(r, buf, 8) == -1 && errno == EAGAIN);
	CHECK(write(w, "ab", 2) == 2 && read(r, buf, 8) == 2);
	close(w);
	CHECK(poll(&q, 1, 0) == 1 && q.revents == POLLHUP);
	close(r);
	/* A late writer that leaves at once, and a late reader. */
	pid_t p = fork();
	if (p == 0) {
		usleep(100000);
		int f = open(name, O_WRONLY);
		_exit(write(f, "late", 4) == 4 ? 0 : 1);
	}
	r = open(name, O_RDONLY);
	CHECK(r >= 0 && read(r, buf, 8) == 4 && memcmp(buf, "late", 4) == 0);
	CHECK(read(r, buf, 8) == 0);
	CHECK(WEXITSTATUS(status_of(p)) == 0);
	close(r);
	p = fork();
	if (p == 0) {
		usleep(100000);
		int f = open(name, O_RDONLY);
		_exit(read(f, buf, 8) == 5 ? 0 : 1);
	}
	w = open(name, O_WRONLY);
	CHECK(w >= 0 && write(w, "hello", 5) == 5);
	CHECK(WEXITSTATUS(status_of(p)) == 0);
	close(w);
	/* Both ends at once; what is left unread goes with the last close. */
	int b = open(name, O_RDWR);
	CHECK(b >= 0 && write(b, "xy", 2) == 2 && read(b, buf, 1) == 1);
	close(b);
	r = open(name, O_RDONLY | O_NONBLOCK);
	CHECK(read(r, buf, 8) == 0);
	close(r);
	CHECK(unlink(name) == 0);
}

/* Browsers mark which of their processes to end first. */
static int oom_says(const char *want)
{
	char buf[16] = "";
	int fd = open("/proc/self/oom_score_adj", O_RDONLY);
	ssize_t n = read(fd, buf, sizeof buf - 1);
	close(fd);
	return n > 0 && strcmp(buf, want) == 0;
}

static int oom_set(const char *to)
{
	int fd = open("/proc/self/oom_score_adj", O_WRONLY);
	int r = write(fd, to, strlen(to)) == (ssize_t)strlen(to) ? 0 : errno;
	close(fd);
	return r;
}

static void oom(void)
{
	pid_t p = fork();
	if (p == 0) {
		if (oom_set("300") || !oom_says("300\n"))
			_exit(1);
		if (oom_set("1001") != EINVAL || oom_set("x") != EINVAL)
			_exit(2);
		pid_t q = fork();
		if (q == 0)
			_exit(oom_says("300\n") ? 0 : 1);
		_exit(WEXITSTATUS(status_of(q)) == 0 && oom_says("300\n") ? 0 : 3);
	}
	CHECK(WEXITSTATUS(status_of(p)) == 0);
	int fd = open("/proc/sys/fs/inotify/max_user_watches", O_RDONLY);
	CHECK(fd >= 0);
	close(fd);
}

int main(int argc, char **argv)
{
	self = argv[0];
	if (argc > 1 && strcmp(argv[1], "child") == 0)
		return 42;
	if (argc > 2 && strcmp(argv[1], "closed") == 0)
		return fcntl(atoi(argv[2]), F_GETFD) == -1 && errno == EBADF ? 43 : 1;
	fork_wait();
	wait_id();
	cow();
	pipes();
	signals();
	exec();
	groups();
	vm_copy();
	pidfd();
	fifo();
	oom();
	printf("%d failures\n", failures);
	return failures ? 1 : 0;
}
