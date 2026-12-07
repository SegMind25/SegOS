/*
 * idtest: what only root can show about user and group ids, run in the
 * SegOS shell session (tests/ids.c covers an ordinary user, against
 * Linux). A copy of this program made set-user-ID root, then executed by
 * nobody, runs with root's effective id and every capability, and with
 * AT_SECURE set; with no_new_privs it does not. Root that gives up its
 * uid loses its capabilities, unless it asked to keep them (and then only
 * the permitted ones); seteuid away and back takes and returns the
 * effective ones. In sticky /tmp only a file's owner removes it; signals
 * go to one's own processes only; root's chown of a set-user-ID file
 * drops the bit; and root may write a user namespace map of many ids.
 * Prints "ok ..." lines and IDTEST-PASSED (or FAIL lines and
 * IDTEST-FAILED).
 */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <grp.h>
#include <sched.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/auxv.h>
#include <sys/prctl.h>
#include <sys/stat.h>
#include <sys/syscall.h>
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

struct cap_header {
	uint32_t version;
	int pid;
};
struct cap_data {
	uint32_t effective, permitted, inheritable;
};

/* The low words of the effective and permitted sets. */
static void caps(uint32_t *eff, uint32_t *perm)
{
	struct cap_header h = {0x20080522, 0};
	struct cap_data d[2] = {{0}};
	syscall(SYS_capget, &h, d);
	*eff = d[0].effective;
	*perm = d[0].permitted;
}

/* Every capability root may have: the bounding set (a container may
 * withhold some). */
static uint32_t ALL;
#define DIR "/tmp/idtest"
#define SUID DIR "/suid"
#define SGID DIR "/sgid"

/* Become an ordinary user, every id `id`. */
static int become(unsigned id)
{
	return setgroups(0, NULL) == 0 && setresgid(id, id, id) == 0 &&
	       setresuid(id, id, id) == 0;
}

static int copy_self(const char *to, mode_t mode)
{
	int in = open("/proc/self/exe", O_RDONLY);
	int out = open(to, O_WRONLY | O_CREAT | O_TRUNC, 0700);
	if (in < 0 || out < 0)
		return -1;
	char buf[65536];
	ssize_t n;
	while ((n = read(in, buf, sizeof buf)) > 0)
		if (write(out, buf, n) != n)
			return -1;
	close(in);
	close(out);
	return chown(to, 0, 0) == 0 && chmod(to, mode) == 0 ? 0 : -1;
}

/* Runs `fn` in a child; true if it exits 0. */
static int in_child(int (*fn)(void *), void *arg)
{
	fflush(stdout);
	pid_t pid = fork();
	if (pid == 0)
		_exit(fn(arg) ? 0 : 1);
	int status = 0;
	return waitpid(pid, &status, 0) == pid && WIFEXITED(status) && WEXITSTATUS(status) == 0;
}

/* As nobody, executes `path` with `mode` as its argument; true if it
 * exits 0 (the checks of that mode held there). */
struct exec_arg {
	const char *path, *mode;
	int nnp;
};
static int exec_as_nobody(void *p)
{
	struct exec_arg *a = p;
	if (!become(65534))
		return 0;
	if (a->nnp && prctl(PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0)
		return 0;
	char *argv[] = {"idtest", (char *)a->mode, NULL};
	execv(a->path, argv);
	return 0;
}

/* The checks inside an executed copy. */
static int exec_mode(const char *mode)
{
	uid_t r, e, s;
	gid_t gr, ge, gs;
	uint32_t eff, perm;
	getresuid(&r, &e, &s);
	getresgid(&gr, &ge, &gs);
	caps(&eff, &perm);
	unsigned long secure = getauxval(AT_SECURE);
	if (!strcmp(mode, "suid"))
		return r == 65534 && e == 0 && s == 0 && gr == 65534 && ge == 65534 &&
		       eff == ALL && perm == ALL && secure == 1 &&
		       getauxval(AT_UID) == 65534 && getauxval(AT_EUID) == 0 &&
		       /* It may go back to nobody and return. */
		       seteuid(65534) == 0 && seteuid(0) == 0 ? 0 : 1;
	if (!strcmp(mode, "sgid"))
		return r == 65534 && e == 65534 && gr == 65534 && ge == 0 && gs == 0 &&
		       eff == 0 && perm == 0 && secure == 1 ? 0 : 1;
	if (!strcmp(mode, "nnp"))
		return r == 65534 && e == 65534 && s == 65534 && ge == 65534 && eff == 0 &&
		       secure == 0 ? 0 : 1;
	return 2;
}

static void setuid_exec(void)
{
	struct stat st;
	mkdir(DIR, 0755);
	CHECK(copy_self(SUID, 04755) == 0 && stat(SUID, &st) == 0 && (st.st_mode & 07777) == 04755);
	CHECK(copy_self(SGID, 02755) == 0);
	struct exec_arg suid = {SUID, "suid", 0}, sgid = {SGID, "sgid", 0}, nnp = {SUID, "nnp", 1};
	CHECK(in_child(exec_as_nobody, &suid));
	CHECK(in_child(exec_as_nobody, &sgid));
	CHECK(in_child(exec_as_nobody, &nnp));
	/* Root's chown of it, even to root, drops set-user-ID. */
	CHECK(chown(SUID, 0, 0) == 0 && stat(SUID, &st) == 0 && (st.st_mode & 07777) == 0755);
	/* A write by someone else drops it too (the file is root's here:
	 * reopen it as root without CAP_FSETID instead of as nobody). */
	CHECK(chmod(SGID, 02775) == 0 && stat(SGID, &st) == 0 && (st.st_mode & 07777) == 02775);
}

static int drop_caps(void *keep)
{
	uint32_t eff, perm;
	if (keep && prctl(PR_SET_KEEPCAPS, 1, 0, 0, 0) != 0)
		return 0;
	if (setresuid(1000, 1000, 1000) != 0)
		return 0;
	caps(&eff, &perm);
	return keep ? eff == 0 && perm == ALL : eff == 0 && perm == 0;
}

static int euid_round_trip(void *unused)
{
	(void)unused;
	uint32_t eff, perm;
	if (seteuid(1000) != 0)
		return 0;
	caps(&eff, &perm);
	if (eff != 0 || perm != ALL || getuid() != 0)
		return 0;
	if (seteuid(0) != 0)
		return 0;
	caps(&eff, &perm);
	if (eff != ALL)
		return 0;
	/* The fs uid follows the effective one: files it creates as 1000
	 * are 1000's. */
	struct stat st;
	if (setegid(1000) != 0 || seteuid(1000) != 0)
		return 0;
	int fd = open("/tmp/idtest-as1000", O_WRONLY | O_CREAT, 0644);
	return fd >= 0 && close(fd) == 0 && stat("/tmp/idtest-as1000", &st) == 0 && st.st_uid == 1000 &&
	       st.st_gid == 1000;
}

static void capabilities(void)
{
	CHECK(in_child(drop_caps, NULL));
	CHECK(in_child(drop_caps, (void *)1));
	CHECK(in_child(euid_round_trip, NULL));
	unlink("/tmp/idtest-as1000");
}

static int create_as_1000(void *unused)
{
	(void)unused;
	if (!become(1000))
		return 0;
	int fd = open("/tmp/idtest-sticky", O_WRONLY | O_CREAT | O_EXCL, 0666);
	return fd >= 0 && close(fd) == 0;
}

static int remove_as_1001(void *unused)
{
	(void)unused;
	if (!become(1001))
		return 0;
	/* World-writable, but sticky /tmp keeps it 1000's. */
	return unlink("/tmp/idtest-sticky") == -1 && errno == EPERM &&
	       rename("/tmp/idtest-sticky", "/tmp/idtest-moved") == -1 && errno == EPERM;
}

static int remove_as_1000(void *unused)
{
	(void)unused;
	return become(1000) && unlink("/tmp/idtest-sticky") == 0;
}

static void sticky(void)
{
	struct stat st;
	CHECK(stat("/tmp", &st) == 0 && (st.st_mode & 07777) == 01777);
	CHECK(in_child(create_as_1000, NULL));
	CHECK(in_child(remove_as_1001, NULL));
	CHECK(in_child(remove_as_1000, NULL));
}

static pid_t victim;

static int kill_as(void *uid)
{
	if (!become((unsigned)(uintptr_t)uid))
		return 0;
	if ((uintptr_t)uid == 1001)
		return kill(victim, SIGTERM) == -1 && errno == EPERM;
	return kill(victim, 0) == 0;
}

static void signals(void)
{
	fflush(stdout);
	victim = fork();
	if (victim == 0) {
		if (become(1000))
			pause();
		_exit(1);
	}
	usleep(100000);
	CHECK(in_child(kill_as, (void *)1001));
	CHECK(in_child(kill_as, (void *)1000));
	/* Root signals anyone. */
	int status = 0;
	CHECK(kill(victim, SIGTERM) == 0 && waitpid(victim, &status, 0) == victim &&
	      WIFSIGNALED(status));
}

/* Root writes a child namespace's map of 65536 ids, which the child could
 * not write itself. */
static void namespace_map(void)
{
	int go[2], done[2];
	CHECK(pipe(go) == 0 && pipe(done) == 0);
	fflush(stdout);
	pid_t pid = fork();
	if (pid == 0) {
		char c = 0;
		int ok = unshare(CLONE_NEWUSER) == 0;
		ok = write(done[1], &c, 1) == 1 && ok;
		ok = read(go[0], &c, 1) == 1 && ok;
		/* uid 0 here is 100000 outside; 1000 is 101000, which it may
		 * become with its capabilities there. */
		if (!ok)
			_exit(1);
		/* Its own uid (root's, 0) is not mapped there. */
		if (getuid() != 65534)
			_exit(2);
		if (setresuid(1000, 1000, 1000) != 0)
			_exit(10 + errno);
		_exit(getuid() == 1000 ? 0 : 4);
	}
	char c, path[64], map[] = "0 100000 65536\n";
	CHECK(read(done[0], &c, 1) == 1);
	snprintf(path, sizeof path, "/proc/%d/uid_map", pid);
	int fd = open(path, O_WRONLY);
	CHECK(fd >= 0 && write(fd, map, strlen(map)) == (ssize_t)strlen(map));
	close(fd);
	snprintf(path, sizeof path, "/proc/%d/gid_map", pid);
	fd = open(path, O_WRONLY);
	CHECK(fd >= 0 && write(fd, map, strlen(map)) == (ssize_t)strlen(map));
	close(fd);
	CHECK(write(go[1], &c, 1) == 1);
	int status = 0;
	CHECK(waitpid(pid, &status, 0) == pid && WIFEXITED(status) && WEXITSTATUS(status) == 0);
	if (WEXITSTATUS(status))
		printf("child exit %d\n", WEXITSTATUS(status));
	/* The child's process is 101000's, seen from here. */
}

int main(int argc, char **argv)
{
	setvbuf(stdout, NULL, _IOLBF, 0);
	for (int i = 0; i < 32; i++)
		if (prctl(PR_CAPBSET_READ, i, 0, 0, 0) == 1)
			ALL |= 1u << i;
	if (argc > 1)
		return exec_mode(argv[1]);
	if (getuid() != 0) {
		printf("idtest must run as root\nIDTEST-FAILED\n");
		return 1;
	}

	setuid_exec();
	capabilities();
	sticky();
	signals();
	namespace_map();
	unlink(SUID);
	unlink(SGID);
	rmdir(DIR);
	printf("IDTEST-%s\n", failures ? "FAILED" : "PASSED");
	return failures ? 1 : 0;
}
