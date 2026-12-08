/*
 * Phase 9: cgroup v2, as systemd, container runtimes and Steam's
 * pressure-vessel use it. Mounts cgroup2 (or uses the one mounted),
 * makes cgroups, moves processes between them (children stay in their
 * parent's cgroup), checks cgroup.procs, cgroup.events and
 * /proc/<pid>/cgroup, Linux's rules (no rmdir of a busy cgroup, no
 * controllers handed down from a cgroup with processes), the pids
 * controller's limit when it is available, and a cgroup namespace.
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
#include <sys/mount.h>
#include <sys/stat.h>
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
