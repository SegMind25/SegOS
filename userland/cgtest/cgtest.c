/*
 * Phase 9: cgroup v2, as systemd, container runtimes and Steam's
 * pressure-vessel use it. Mounts cgroup2 (or uses the one mounted),
 * makes cgroups, moves processes between them (children stay in their
 * parent's cgroup), checks cgroup.procs, cgroup.events and
 * /proc/<pid>/cgroup, Linux's rules (no rmdir of a busy cgroup, no
 * controllers handed down from a cgroup with processes), the pids
 * controller's limit when it is available, cpu.max, memory.max and
 * memory.oom.group likewise, cgroup.freeze, and a cgroup namespace.
 * Checked as root on Linux; it needs root, so it is not a conformance
 * test. The shell session runs it: it prints CGTEST-PASSED.
 */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <sched.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/mount.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <time.h>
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

static char root[256];
static char base[300];

static int put(const char *path, const char *text)
{
	int fd = open(path, O_WRONLY);
	if (fd < 0)
		return -1;
	int n = write(fd, text, strlen(text));
	int e = errno;
	close(fd);
	errno = e;
	return n < 0 ? -1 : 0;
}

static int putf(const char *dir, const char *file, const char *text)
{
	char p[512];
	snprintf(p, sizeof p, "%s/%s", dir, file);
	return put(p, text);
}

/* The file's contents, in a static buffer ("" if unreadable). */
static const char *get(const char *dir, const char *file)
{
	static char buf[4096];
	char p[512];
	if (file)
		snprintf(p, sizeof p, "%s/%s", dir, file);
	else
		snprintf(p, sizeof p, "%s", dir);
	buf[0] = 0;
	int fd = open(p, O_RDONLY);
	if (fd < 0)
		return buf;
	int n = read(fd, buf, sizeof buf - 1);
	close(fd);
	buf[n > 0 ? n : 0] = 0;
	return buf;
}

static int has_word(const char *text, const char *word)
{
	size_t n = strlen(word);
	for (const char *s = text; (s = strstr(s, word)); s += n)
		if ((s == text || s[-1] == ' ' || s[-1] == '\n') &&
		    (s[n] == 0 || s[n] == ' ' || s[n] == '\n'))
			return 1;
	return 0;
}

static int move(const char *dir, pid_t pid)
{
	char t[32];
	snprintf(t, sizeof t, "%d\n", pid);
	return putf(dir, "cgroup.procs", t);
}

/* "0::/path" of pid, the path part. */
static const char *cgroup_of(pid_t pid)
{
	static char path[512];
	char p[64];
	snprintf(p, sizeof p, "/proc/%d/cgroup", pid);
	const char *t = get(p, NULL);
	const char *s = strstr(t, "0::");
	path[0] = 0;
	if (s) {
		snprintf(path, sizeof path, "%s", s + 3);
		path[strcspn(path, "\n")] = 0;
	}
	return path;
}

static void find_root(void)
{
	struct stat st;
	if (stat("/sys/fs/cgroup/cgroup.procs", &st) == 0) {
		strcpy(root, "/sys/fs/cgroup");
	} else if (stat("/sys/fs/cgroup/unified/cgroup.procs", &st) == 0) {
		strcpy(root, "/sys/fs/cgroup/unified");
	} else {
		strcpy(root, "/tmp/cgtest-root");
		mkdir(root, 0755);
		CHECK(mount("cgroup2", root, "cgroup2", 0, NULL) == 0);
	}
}

static long number(const char *dir, const char *file, const char *key)
{
	const char *t = get(dir, file);
	const char *at = key ? strstr(t, key) : t;
	return at ? atol(at + (key ? strlen(key) : 0)) : -1;
}

static void nap(int ms)
{
	struct timespec t = {ms / 1000, ms % 1000 * 1000000L};
	nanosleep(&t, NULL);
}

static double seconds(clockid_t c)
{
	struct timespec t;
	clock_gettime(c, &t);
	return t.tv_sec + t.tv_nsec / 1e9;
}

/* A child in `dir` that runs `f` once it is there. */
static pid_t inside(const char *dir, void (*f)(void))
{
	int go[2];
	char c;
	if (pipe(go))
		return -1;
	pid_t p = fork();
	if (p == 0) {
		close(go[1]);
		if (read(go[0], &c, 1) == 1)
			f();
		_exit(0);
	}
	close(go[0]);
	if (move(dir, p) != 0 || write(go[1], "g", 1) != 1)
		kill(p, SIGKILL);
	close(go[1]);
	return p;
}

static void spin(void)
{
	static volatile unsigned long turns;
	for (;;)
		turns++;
}

static volatile unsigned long *counter;

static void count(void)
{
	for (;;)
		++*counter;
}

static void touch(size_t mib)
{
	char *p = mmap(NULL, mib << 20, PROT_READ | PROT_WRITE,
		       MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
	for (size_t i = 0; i < mib << 20; i += 4096)
		p[i] = 1;
	munmap(p, mib << 20);
}

/* Never more than 4 MiB at a time, 40 in all. */
static void modest(void)
{
	for (int i = 0; i < 10; i++)
		touch(4);
}

static void greedy(void)
{
	touch(64);
}

static void waits(void)
{
	pause();
}

static void limits(void)
{
	char l[300];
	int st;
	pid_t p;
	snprintf(l, sizeof l, "%s/segcgtest-limits", root);
	CHECK(mkdir(l, 0755) == 0);

	/* Frozen, a process does nothing, and can still be killed. */
	counter = mmap(NULL, 4096, PROT_READ | PROT_WRITE,
		       MAP_SHARED | MAP_ANONYMOUS, -1, 0);
	p = inside(l, count);
	nap(100);
	CHECK(putf(l, "cgroup.freeze", "1") == 0);
	for (int i = 0; i < 100 && number(l, "cgroup.events", "frozen ") != 1; i++)
		nap(10);
	CHECK(strcmp(get(l, "cgroup.events"), "populated 1\nfrozen 1\n") == 0);
	unsigned long before = *counter;
	nap(100);
	CHECK(before > 0 && *counter == before);
	CHECK(putf(l, "cgroup.freeze", "0") == 0);
	nap(100);
	CHECK(*counter > before);
	CHECK(putf(l, "cgroup.freeze", "1") == 0);
	nap(50);
	kill(p, SIGKILL);
	CHECK(waitpid(p, &st, 0) == p && WIFSIGNALED(st));
	CHECK(putf(l, "cgroup.freeze", "0") == 0);

	if (has_word(get(root, "cgroup.controllers"), "cpu")) {
		putf(root, "cgroup.subtree_control", "+cpu");
		CHECK(strcmp(get(l, "cpu.max"), "max 100000\n") == 0);
		CHECK(putf(l, "cpu.max", "10 100000") == -1 && errno == EINVAL);
		CHECK(putf(l, "cpu.max", "20000 100000") == 0);
		CHECK(strcmp(get(l, "cpu.max"), "20000 100000\n") == 0);
		/* Two of them, sharing a fifth of one CPU. */
		long was = number(l, "cpu.stat", "usage_usec ");
		double start = seconds(CLOCK_MONOTONIC);
		p = inside(l, spin);
		pid_t q = inside(l, spin);
		nap(2000);
		kill(p, SIGKILL);
		kill(q, SIGKILL);
		waitpid(p, &st, 0);
		waitpid(q, &st, 0);
		double share = (number(l, "cpu.stat", "usage_usec ") - was) / 1e6 /
			       (seconds(CLOCK_MONOTONIC) - start);
		printf("ok   (share of a CPU: %.2f)\n", share);
		CHECK(share > 0.1 && share < 0.3);
		CHECK(number(l, "cpu.stat", "nr_throttled ") >= 5);
		CHECK(number(l, "cpu.stat", "throttled_usec ") > 0);
	}

	if (has_word(get(root, "cgroup.controllers"), "memory")) {
		putf(root, "cgroup.subtree_control", "+memory");
		CHECK(strcmp(get(l, "memory.max"), "max\n") == 0);
		CHECK(putf(l, "memory.max", "16M") == 0);
		CHECK(strcmp(get(l, "memory.max"), "16777216\n") == 0);
		p = inside(l, modest);
		CHECK(waitpid(p, &st, 0) == p && WIFEXITED(st));
		CHECK(number(l, "memory.events", "oom_kill ") == 0);
		/* The large one goes, the small one stays. */
		pid_t small = inside(l, waits);
		p = inside(l, greedy);
		CHECK(waitpid(p, &st, 0) == p && WIFSIGNALED(st) && WTERMSIG(st) == SIGKILL);
		CHECK(number(l, "memory.events", "oom_kill ") == 1);
		CHECK(waitpid(small, &st, WNOHANG) == 0);
		/* Or all of them. */
		CHECK(putf(l, "memory.oom.group", "1") == 0);
		p = inside(l, greedy);
		CHECK(waitpid(p, &st, 0) == p && WIFSIGNALED(st));
		CHECK(waitpid(small, &st, 0) == small && WIFSIGNALED(st));
		CHECK(number(l, "memory.events", "oom_kill ") == 3);
	}
	CHECK(rmdir(l) == 0);
}

int main(void)
{
	setvbuf(stdout, NULL, _IOLBF, 0);
	if (getuid() != 0) {
		printf("cgtest must run as root\nCGTEST-FAILED\n");
		return 1;
	}
	find_root();
	char home[512];
	snprintf(home, sizeof home, "%s%s", root, cgroup_of(getpid()));
	snprintf(base, sizeof base, "%s/segcgtest", root);
	rmdir(base);

	CHECK(mkdir(base, 0755) == 0);
	CHECK(mkdir(base, 0755) == -1 && errno == EEXIST);
	CHECK(strcmp(get(base, "cgroup.procs"), "") == 0);
	CHECK(strcmp(get(base, "cgroup.events"), "populated 0\nfrozen 0\n") == 0);
	CHECK(strcmp(get(base, "cgroup.type"), "domain\n") == 0);
	CHECK(strcmp(get(base, "cgroup.max.descendants"), "max\n") == 0);
	char procs[400];
	snprintf(procs, sizeof procs, "%s/cgroup.procs", base);
	CHECK(unlink(procs) == -1);

	/* A child moved in; its own child stays there too. */
	int ctl[2], back[2];
	pipe(ctl);
	pipe(back);
	pid_t child = fork();
	if (child == 0) {
		close(ctl[1]);
		char c;
		while (read(ctl[0], &c, 1) == 1) {
			if (c == 'f') {
				pid_t g = fork();
				if (g == 0) {
					char r = strcmp(cgroup_of(getpid()), "/segcgtest") == 0;
					_exit(r ? 0 : 1);
				}
				int s;
				waitpid(g, &s, 0);
				char r = WIFEXITED(s) && WEXITSTATUS(s) == 0 ? 'y' : 'n';
				write(back[1], &r, 1);
			} else if (c == 'n') {
				/* A cgroup namespace rooted here. */
				pid_t g = fork();
				if (g == 0) {
					if (unshare(CLONE_NEWCGROUP) != 0)
						_exit(2);
					_exit(strcmp(cgroup_of(getpid()), "/") == 0 ? 0 : 1);
				}
				int s;
				waitpid(g, &s, 0);
				char r = WIFEXITED(s) && WEXITSTATUS(s) == 0 ? 'y' : 'n';
				write(back[1], &r, 1);
			}
		}
		_exit(0);
	}
	close(ctl[0]);
	close(back[1]);
	CHECK(move(base, child) == 0);
	CHECK(strcmp(cgroup_of(child), "/segcgtest") == 0);
	char want[32];
	snprintf(want, sizeof want, "%d\n", child);
	CHECK(strcmp(get(base, "cgroup.procs"), want) == 0);
	CHECK(strcmp(get(base, "cgroup.events"), "populated 1\nfrozen 0\n") == 0);
	CHECK(rmdir(base) == -1 && errno == EBUSY);
	char r = 0;
	write(ctl[1], "f", 1);
	read(back[0], &r, 1);
	CHECK(r == 'y');
	write(ctl[1], "n", 1);
	read(back[0], &r, 1);
	CHECK(r == 'y');

	/* Down one level: the parent is populated through it. */
	char a[400];
	snprintf(a, sizeof a, "%s/a", base);
	CHECK(mkdir(a, 0755) == 0);
	CHECK(strstr(get(base, "cgroup.stat"), "nr_descendants 1\n") != NULL);
	CHECK(move(a, child) == 0);
	CHECK(strcmp(cgroup_of(child), "/segcgtest/a") == 0);
	CHECK(strcmp(get(base, "cgroup.procs"), "") == 0);
	CHECK(strcmp(get(base, "cgroup.events"), "populated 1\nfrozen 0\n") == 0);
	CHECK(putf(base, "cgroup.subtree_control", "+nosuch") == -1 && errno == EINVAL);
	CHECK(put("/proc/self/cgroup", "0::/") == -1);

	/* The pids controller, where this hierarchy has it. */
	if (has_word(get(root, "cgroup.controllers"), "pids")) {
		putf(root, "cgroup.subtree_control", "+pids");
		CHECK(has_word(get(base, "cgroup.controllers"), "pids"));
		CHECK(putf(base, "cgroup.subtree_control", "+pids") == 0);
		CHECK(has_word(get(base, "cgroup.subtree_control"), "pids"));
		/* No internal processes: base cannot take one now. */
		CHECK(move(base, child) == -1 && errno == EBUSY);
		CHECK(strcmp(get(a, "pids.max"), "max\n") == 0);
		CHECK(strcmp(get(a, "pids.current"), "1\n") == 0);
		char b[400];
		snprintf(b, sizeof b, "%s/b", base);
		CHECK(mkdir(b, 0755) == 0);
		CHECK(putf(b, "pids.max", "1") == 0);
		CHECK(strcmp(get(b, "pids.max"), "1\n") == 0);
		CHECK(move(b, getpid()) == 0);
		pid_t p = fork();
		int fork_errno = errno;
		if (p == 0)
			_exit(0);
		if (p > 0)
			waitpid(p, NULL, 0);
		CHECK(p == -1 && fork_errno == EAGAIN);
		CHECK(strcmp(get(b, "pids.events"), "max 1\n") == 0);
		CHECK(move(home, getpid()) == 0);
		CHECK(rmdir(b) == 0);
		CHECK(putf(base, "cgroup.subtree_control", "-pids") == 0);
	}

	/* Limits on CPU time and memory, and freezing: in a cgroup of their
	 * own, next to this one. */
	limits();

	/* Cleaning up. */
	close(ctl[1]);
	int st;
	CHECK(waitpid(child, &st, 0) == child && WIFEXITED(st));
	CHECK(strcmp(get(base, "cgroup.events"), "populated 0\nfrozen 0\n") == 0);
	CHECK(rmdir(base) == -1 && errno == EBUSY);
	CHECK(rmdir(a) == 0);
	CHECK(rmdir(base) == 0);
	CHECK(access(base, F_OK) == -1 && errno == ENOENT);
	printf("CGTEST-%s\n", failures ? "FAILED" : "PASSED");
	return failures ? 1 : 0;
}
