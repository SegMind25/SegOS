/*
 * Conformance test: user and group ids as an ordinary user sees them.
 * Started as root, it first becomes nobody (65534), so the output is the
 * same whoever runs it: the set*id rules for a user without privilege,
 * the permission bits of files and directories (read, write, search,
 * execute), what chmod and chown allow their owner, access(2), signals to
 * other users' processes, /proc/self/status, and a user namespace that
 * maps the caller's own uid to root (who then has every capability over
 * the caller's files, and nothing it may not map). `cargo xtask test` runs
 * it on Linux and on SegOS; both must print exactly ids.expected.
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
#include <sys/fsuid.h>
#include <sys/mman.h>
#include <sys/prctl.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/un.h>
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

/* What capget reports (version 3, the effective set's low word). */
struct cap_header {
	uint32_t version;
	int pid;
};
struct cap_data {
	uint32_t effective, permitted, inheritable;
};

static uint32_t effective_caps(void)
{
	struct cap_header h = {0x20080522, 0};
	struct cap_data d[2];
	if (syscall(SYS_capget, &h, d) != 0)
		return 0xdead;
	return d[0].effective;
}

static uid_t me;
/* A process of another user (root's): a helper forked before becoming
 * nobody, or process 1 when started as an ordinary user. */
static pid_t other = 1;
static gid_t my_gid;
static char dir[] = "/tmp/idsXXXXXX";
static char path[128];

static const char *at(const char *name)
{
	snprintf(path, sizeof path, "%s/%s", dir, name);
	return path;
}

static int write_file(const char *p, const char *text)
{
	int fd = open(p, O_WRONLY | O_CREAT | O_TRUNC, 0644);
	if (fd < 0)
		return -1;
	int ok = write(fd, text, strlen(text)) == (ssize_t)strlen(text);
	return close(fd) == 0 && ok ? 0 : -1;
}

static int opens(const char *p, int flags)
{
	int fd = open(p, flags);
	if (fd < 0)
		return 0;
	close(fd);
	return 1;
}

static void set_ids(void)
{
	uid_t r, e, s;
	gid_t gr, ge, gs;
	CHECK(getresuid(&r, &e, &s) == 0 && r == me && e == me && s == me);
	CHECK(getresgid(&gr, &ge, &gs) == 0 && gr == my_gid && ge == my_gid && gs == my_gid);
	CHECK(effective_caps() == 0);
	CHECK(setuid(0) == -1 && errno == EPERM);
	CHECK(seteuid(0) == -1 && errno == EPERM);
	CHECK(setresuid(-1, 0, -1) == -1 && errno == EPERM);
	CHECK(setreuid(0, -1) == -1 && errno == EPERM);
	CHECK(setgid(0) == -1 && errno == EPERM);
	CHECK(setgroups(0, NULL) == -1 && errno == EPERM);
	/* Its own ids are always allowed. */
	CHECK(setuid(me) == 0 && setresuid(-1, me, -1) == 0 && setreuid(me, me) == 0);
	CHECK(setgid(my_gid) == 0 && setresgid(my_gid, my_gid, my_gid) == 0);
	/* setfsuid never fails: it returns the old fs uid, changing nothing
	 * it may not take. */
	CHECK(setfsuid(0) == (int)me && setfsuid(-1) == (int)me);
	CHECK(setfsgid(0) == (int)my_gid && setfsgid(-1) == (int)my_gid);
	CHECK(getauxval(AT_SECURE) == 0);
}

static void files(void)
{
	struct stat st;
	char b[8];
	CHECK(write_file(at("f"), "data") == 0);
	CHECK(stat(path, &st) == 0 && st.st_uid == me && st.st_gid == my_gid);
	CHECK((st.st_mode & 07777) == (0644 & ~022));
	CHECK(chmod(path, 0) == 0);
	CHECK(!opens(path, O_RDONLY) && errno == EACCES);
	CHECK(!opens(path, O_WRONLY) && errno == EACCES);
	CHECK(access(path, R_OK) == -1 && errno == EACCES);
	CHECK(access(path, F_OK) == 0);
	CHECK(faccessat(AT_FDCWD, path, W_OK, AT_EACCESS) == -1 && errno == EACCES);
	CHECK(truncate(path, 0) == -1 && errno == EACCES);
	CHECK(chmod(path, 0200) == 0);
	CHECK(!opens(path, O_RDONLY) && opens(path, O_WRONLY));
	CHECK(access(path, W_OK) == 0 && access(path, R_OK | W_OK) == -1);
	CHECK(chmod(path, 0400) == 0);
	CHECK(opens(path, O_RDONLY) && !opens(path, O_RDWR) && !opens(path, O_RDONLY | O_TRUNC));
	/* A file created by this open opens whatever its mode. */
	int fd = open(at("new"), O_RDWR | O_CREAT | O_EXCL, 0444);
	CHECK(fd >= 0 && write(fd, "x", 1) == 1 && close(fd) == 0);
	CHECK(!opens(path, O_RDWR) && errno == EACCES);
	/* Owners: anything to itself, nothing to others. */
	CHECK(chown(path, -1, -1) == 0 && chown(path, me, my_gid) == 0);
	/* An open file alone, without a path. */
	fd = open(path, O_RDONLY);
	CHECK(fchownat(fd, "", me, my_gid, AT_EMPTY_PATH) == 0);
	CHECK(fchownat(fd, "", me, my_gid, 0) == -1 && errno == ENOENT && close(fd) == 0);
	CHECK(chown(path, me == 1 ? 2 : 1, -1) == -1 && errno == EPERM);
	/* Changing nothing is allowed on any file. */
	CHECK(chown("/", -1, -1) == 0);
	CHECK(chown("/", 0, -1) == -1 && errno == EPERM);
	CHECK(chmod("/", 0755) == -1 && errno == EPERM);
	CHECK(utimensat(AT_FDCWD, "/", NULL, 0) == -1 && errno == EACCES);
	struct timespec t[2] = {{1, 0}, {1, 0}};
	CHECK(utimensat(AT_FDCWD, "/", t, 0) == -1 && errno == EPERM);
	CHECK(utimensat(AT_FDCWD, path, t, 0) == 0 && stat(path, &st) == 0 && st.st_mtime == 1);
	/* Even a chown that changes nothing drops set-user-ID. */
	CHECK(chmod(path, 04755) == 0 && chown(path, -1, -1) == 0 && stat(path, &st) == 0 &&
	      (st.st_mode & 07777) == 0755);
	/* Set-group-ID needs the file's group (its own here). */
	CHECK(chmod(path, 02755) == 0 && stat(path, &st) == 0 && (st.st_mode & 07777) == 02755);
	/* Execute: needs an x bit. */
	CHECK(write_file(at("script"), "#!/bin/sh\nexit 7\n") == 0);
	char *argv[] = {"script", NULL};
	CHECK(execv(path, argv) == -1 && errno == EACCES);
	CHECK(access(path, X_OK) == -1 && errno == EACCES);
	CHECK(chmod(path, 0755) == 0 && access(path, X_OK) == 0);
	fflush(stdout);
	pid_t pid = fork();
	if (pid == 0) {
		execv(path, argv);
		_exit(99);
	}
	int status = 0;
	CHECK(waitpid(pid, &status, 0) == pid && WIFEXITED(status) && WEXITSTATUS(status) == 7);
	(void)b;
}

static int mine(int fd)
{
	struct stat st;
	return fstat(fd, &st) == 0 && st.st_uid == me && st.st_gid == my_gid;
}

static int link_is(const char *p, const char *want)
{
	char b[64];
	ssize_t n = readlink(p, b, sizeof b);
	return n == (ssize_t)strlen(want) && memcmp(b, want, n) == 0;
}

/* Opens descriptor `fd` again by its name in /dev/fd, as a shell's
 * `<(...)` has programs do. */
static int again(int fd, int flags)
{
	snprintf(path, sizeof path, "/dev/fd/%d", fd);
	return open(path, flags);
}

static void descriptors(void)
{
	int p[2], sv[2], a, m;
	char b[8];
	CHECK(link_is("/dev/fd", "/proc/self/fd") && link_is("/dev/stdin", "/proc/self/fd/0"));
	CHECK(link_is("/dev/stdout", "/proc/self/fd/1") && link_is("/dev/stderr", "/proc/self/fd/2"));
	CHECK(pipe(p) == 0 && mine(p[0]) && mine(p[1]));
	CHECK((a = again(p[1], O_WRONLY)) >= 0 && write(a, "pipe", 4) == 4 && close(a) == 0);
	CHECK((a = again(p[0], O_RDONLY)) >= 0 && read(a, b, 8) == 4 && close(a) == 0);
	CHECK(socketpair(AF_UNIX, SOCK_STREAM, 0, sv) == 0 && mine(sv[0]));
	CHECK((m = memfd_create("m", 0)) >= 0 && mine(m) && write(m, "mem", 3) == 3);
	CHECK((a = again(m, O_RDWR)) >= 0 && read(a, b, 8) == 3 && close(a) == 0);
	/* A named pipe (make's job server). */
	CHECK(mkfifo(at("fifo"), 0600) == 0);
	CHECK((a = open(at("fifo"), O_RDWR)) >= 0 && mine(a) && write(a, "fifo", 4) == 4);
	CHECK(read(a, b, 8) == 4 && close(a) == 0 && unlink(at("fifo")) == 0);
}

static void directories(void)
{
	char d[128], inner[160];
	snprintf(d, sizeof d, "%s/d", dir);
	snprintf(inner, sizeof inner, "%s/inner", d);
	CHECK(mkdir(d, 0700) == 0 && write_file(inner, "in") == 0);
	/* No search permission: nothing inside can be reached. */
	CHECK(chmod(d, 0600) == 0);
	struct stat st;
	CHECK(stat(inner, &st) == -1 && errno == EACCES);
	CHECK(!opens(inner, O_RDONLY) && errno == EACCES);
	CHECK(chdir(d) == -1 && errno == EACCES);
	CHECK(opens(d, O_RDONLY | O_DIRECTORY));
	/* Search but no read: names work, listing does not. */
	CHECK(chmod(d, 0300) == 0);
	CHECK(stat(inner, &st) == 0 && opens(inner, O_RDONLY));
	CHECK(!opens(d, O_RDONLY | O_DIRECTORY) && errno == EACCES);
	/* No write permission: no new names, no removals, no renames. */
	CHECK(chmod(d, 0500) == 0);
	char other[160];
	snprintf(other, sizeof other, "%s/other", d);
	CHECK(open(other, O_WRONLY | O_CREAT, 0644) == -1 && errno == EACCES);
	CHECK(mkdir(other, 0755) == -1 && errno == EACCES);
	CHECK(symlink("x", other) == -1 && errno == EACCES);
	CHECK(link(inner, other) == -1 && errno == EACCES);
	CHECK(unlink(inner) == -1 && errno == EACCES);
	CHECK(rename(inner, other) == -1 && errno == EACCES);
	CHECK(rename(inner, at("moved")) == -1 && errno == EACCES);
	CHECK(rmdir(d) == -1 && errno == ENOTEMPTY);
	CHECK(chmod(d, 0700) == 0 && rename(inner, other) == 0 && unlink(other) == 0);
	CHECK(rmdir(d) == 0);
	/* Removing from the root directory (root's, not writable to others). */
	CHECK(unlink("/nonexistent-ids-test") == -1 && errno == ENOENT);
	CHECK(mkdir("/ids-test", 0755) == -1 && errno == EACCES);
}

static void signals(void)
{
	CHECK(kill(other, 0) == -1 && errno == EPERM);
	CHECK(kill(other, SIGUSR1) == -1 && errno == EPERM);
	/* Its own children are fine. */
	fflush(stdout);
	pid_t pid = fork();
	if (pid == 0) {
		pause();
		_exit(0);
	}
	int status = 0;
	CHECK(kill(pid, 0) == 0 && kill(pid, SIGTERM) == 0);
	CHECK(waitpid(pid, &status, 0) == pid && WIFSIGNALED(status) && WTERMSIG(status) == SIGTERM);
}

/* /proc/<pid>/root and cwd lead to the directories themselves, for those
 * who may trace the process. */
static void proc_dirs(void)
{
	struct stat a, b;
	char p[64], cwd[64];
	CHECK(chdir(dir) == 0 && link_is("/proc/self/cwd", dir) && chdir("/") == 0);
	CHECK(link_is("/proc/self/root", "/"));
	CHECK(stat("/proc/self/root/", &a) == 0 && stat("/", &b) == 0 && a.st_ino == b.st_ino);
	CHECK(stat("/proc/self/root/proc/self/root", &a) == 0 && S_ISDIR(a.st_mode));
	int fd = open("/proc/self/root", O_RDONLY | O_DIRECTORY);
	CHECK(fd >= 0 && close(fd) == 0);
	snprintf(p, sizeof p, "/proc/%d/root", other);
	CHECK(readlink(p, cwd, sizeof cwd) == -1 && errno == EACCES);
	CHECK(open(p, O_RDONLY) == -1 && errno == EACCES);
}

/* /proc/self/status's Uid: line: four equal numbers, the caller's. */
static int status_ids(const char *key, unsigned want)
{
	char buf[4096];
	int fd = open("/proc/self/status", O_RDONLY);
	ssize_t n = fd < 0 ? -1 : read(fd, buf, sizeof buf - 1);
	if (fd >= 0)
		close(fd);
	if (n <= 0)
		return 0;
	buf[n] = 0;
	char *line = strstr(buf, key);
	unsigned a, b, c, d;
	return line && sscanf(line + strlen(key), "%u %u %u %u", &a, &b, &c, &d) == 4 &&
	       a == want && b == want && c == want && d == want;
}

static void proc_status(void)
{
	CHECK(status_ids("\nUid:", me));
	CHECK(status_ids("\nGid:", my_gid));
	struct stat st;
	CHECK(stat("/proc/self", &st) == 0 && st.st_uid == me && st.st_gid == my_gid);
	char p[32];
	snprintf(p, sizeof p, "/proc/%d", other);
	CHECK(stat(p, &st) == 0 && st.st_uid == 0);
}

static int write_text(const char *p, const char *text)
{
	int fd = open(p, O_WRONLY);
	if (fd < 0)
		return -1;
	int ok = write(fd, text, strlen(text)) == (ssize_t)strlen(text);
	int e = errno;
	close(fd);
	errno = e;
	return ok ? 0 : -1;
}

/* In a child: a user namespace where the caller's uid is root. */
static int in_namespace(void)
{
	char map[64];
	struct stat st;
	if (unshare(CLONE_NEWUSER) != 0)
		return 1;
	/* Only its own uid, once. */
	snprintf(map, sizeof map, "0 %u 2\n", me);
	CHECK(write_text("/proc/self/uid_map", map) == -1 && errno == EPERM);
	snprintf(map, sizeof map, "0 %u 1\n", me);
	CHECK(write_text("/proc/self/uid_map", map) == 0);
	snprintf(map, sizeof map, "0 %u 1\n", my_gid);
	CHECK(write_text("/proc/self/gid_map", map) == -1 && errno == EPERM);
	CHECK(write_text("/proc/self/setgroups", "deny") == 0);
	CHECK(write_text("/proc/self/gid_map", map) == 0);
	CHECK(getuid() == 0 && geteuid() == 0 && getgid() == 0);
	CHECK(effective_caps() == 0xffffffff);
	CHECK(setgroups(0, NULL) == -1 && errno == EPERM);
	/* Its files are root's here; others' are nobody's. */
	CHECK(stat(at("f"), &st) == 0 && st.st_uid == 0 && st.st_gid == 0);
	CHECK(stat("/", &st) == 0 && st.st_uid == 65534);
	/* Every capability over its own files: CAP_DAC_OVERRIDE... */
	CHECK(chmod(at("f"), 0) == 0 && opens(at("f"), O_RDWR));
	/* ...but none over files of ids it cannot map. */
	CHECK(mkdir("/ids-test", 0755) == -1 && errno == EACCES);
	CHECK(chown(at("f"), 1, -1) == -1 && errno == EINVAL);
	CHECK(setuid(1) == -1 && errno == EINVAL);
	CHECK(kill(other, 0) == -1 && errno == EPERM);
	return failures ? 1 : 0;
}

static void user_namespace(void)
{
	fflush(stdout);
	pid_t pid = fork();
	if (pid == 0)
		_exit(in_namespace());
	int status = 0;
	CHECK(waitpid(pid, &status, 0) == pid && WIFEXITED(status) && WEXITSTATUS(status) == 0);
}

/* Who is on the other end of a socket, and who sent a message: the ids of
 * whoever connected, which a D-Bus daemon goes by. */
static void sockets(void)
{
	int sv[2];
	struct ucred cr = { 0, 0, 0 };
	socklen_t len = sizeof cr;
	CHECK(socketpair(AF_UNIX, SOCK_STREAM, 0, sv) == 0);
	CHECK(getsockopt(sv[0], SOL_SOCKET, SO_PEERCRED, &cr, &len) == 0 && len == sizeof cr);
	CHECK(cr.pid == getpid() && cr.uid == me && cr.gid == my_gid);
	int on = 1;
	CHECK(setsockopt(sv[1], SOL_SOCKET, SO_PASSCRED, &on, sizeof on) == 0);
	CHECK(write(sv[0], "x", 1) == 1);
	char c, control[64];
	struct iovec iov = { &c, 1 };
	struct msghdr m = { .msg_iov = &iov, .msg_iovlen = 1, .msg_control = control,
			    .msg_controllen = sizeof control };
	CHECK(recvmsg(sv[1], &m, 0) == 1);
	struct cmsghdr *h = CMSG_FIRSTHDR(&m);
	CHECK(h && h->cmsg_type == SCM_CREDENTIALS);
	if (h)
		memcpy(&cr, CMSG_DATA(h), sizeof cr);
	CHECK(cr.pid == getpid() && cr.uid == me && cr.gid == my_gid);
	close(sv[0]);
	close(sv[1]);

	struct sockaddr_un a = { .sun_family = AF_UNIX };
	snprintf(a.sun_path, sizeof a.sun_path, "%s/s", dir);
	int srv = socket(AF_UNIX, SOCK_STREAM, 0), cl = socket(AF_UNIX, SOCK_STREAM, 0);
	CHECK(bind(srv, (struct sockaddr *)&a, sizeof a) == 0 && listen(srv, 1) == 0);
	CHECK(connect(cl, (struct sockaddr *)&a, sizeof a) == 0);
	int s = accept(srv, NULL, NULL);
	len = sizeof cr;
	CHECK(getsockopt(s, SOL_SOCKET, SO_PEERCRED, &cr, &len) == 0 && cr.uid == me &&
	      cr.gid == my_gid);
	len = sizeof cr;
	CHECK(getsockopt(cl, SOL_SOCKET, SO_PEERCRED, &cr, &len) == 0 && cr.uid == me &&
	      cr.gid == my_gid);
	close(s);
	close(cl);
	close(srv);
	unlink(a.sun_path);
}

int main(void)
{
	setvbuf(stdout, NULL, _IOLBF, 0);
	if (getuid() == 0) {
		/* Leave a process of root's behind (until this one exits and
		 * closes the pipe), then become an ordinary user: nobody. */
		int helper[2];
		char c;
		if (pipe(helper) != 0)
			return 2;
		other = fork();
		if (other == 0) {
			close(helper[1]);
			while (read(helper[0], &c, 1) > 0)
				;
			_exit(0);
		}
		close(helper[0]);
		if (setgroups(0, NULL) != 0 || setresgid(65534, 65534, 65534) != 0 ||
		    setresuid(65534, 65534, 65534) != 0) {
			printf("cannot become nobody\n");
			return 2;
		}
		/* Changing ids made it undumpable: its /proc files would be
		 * root's. */
		prctl(PR_SET_DUMPABLE, 1);
	}
	me = getuid();
	my_gid = getgid();
	umask(022);
	if (!mkdtemp(dir)) {
		printf("mkdtemp: %d\n", errno);
		return 2;
	}
	printf("# set*id without privilege\n");
	set_ids();
	printf("# files\n");
	files();
	printf("# descriptors\n");
	descriptors();
	printf("# directories\n");
	directories();
	printf("# a process's directories in /proc\n");
	proc_dirs();
	printf("# signals\n");
	signals();
	printf("# sockets\n");
	sockets();
	printf("# /proc\n");
	proc_status();
	printf("# a user namespace of its own\n");
	user_namespace();
	chmod(at("f"), 0644);
	unlink(at("f"));
	unlink(at("new"));
	unlink(at("script"));
	rmdir(dir);
	printf("%s\n", failures ? "FAILED" : "PASSED");
	return failures ? 1 : 0;
}
