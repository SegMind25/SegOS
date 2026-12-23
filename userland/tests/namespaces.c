/*
 * Phase 8 conformance test: user and PID namespaces, as Chromium's
 * sandbox uses them: unshare and clone with CLONE_NEWUSER and
 * CLONE_NEWPID; uid_map, gid_map and setgroups, written from inside and
 * from outside; ids and file owners as a namespace sees them; pid 1, the
 * numbering of its children, the reaping of orphans and the signals init
 * ignores in a new PID namespace; and the end of the namespace with its
 * init; network namespaces (nothing reachable, abstract unix names of
 * their own); mount namespaces (a private mount table, a tmpfs mount
 * invisible outside it); chroot, and CLONE_FS sharing the root, working
 * directory and umask (Chromium chroots its sandbox into a dead process's
 * /proc/<pid>/fdinfo that way); setns with the files /proc/<pid>/ns
 * links lead to, their NS_GET_* ioctls, cgroup namespaces, and /proc
 * mounted in a PID namespace (its processes, numbered as there); and what
 * bubblewrap builds its sandboxes with: mountinfo, single files mounted,
 * read-only binds, mount_setattr, pivot_root, lazy unmounts, and openat2. `cargo xtask test` runs it on Linux and on
 * SegOS; both must print exactly namespaces.expected and exit with 0. It
 * never prints an id, so the output is the same whoever runs it.
 */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <grp.h>
#include <limits.h>
#include <poll.h>
#include <pthread.h>
#include <sched.h>
#include <signal.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <arpa/inet.h>
#include <netinet/in.h>
#include <sys/ioctl.h>
#include <sys/socket.h>
#include <sys/mount.h>
#include <sys/stat.h>
#include <sys/un.h>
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

static void section(const char *name)
{
	printf("# %s\n", name);
}

static uid_t outer_uid;
static gid_t outer_gid;
/* A file this program created (so it belongs to the outer uid). */
static char file[64];
static char buf[256];

static int write_file(const char *path, const char *text)
{
	int fd = open(path, O_WRONLY);
	if (fd < 0)
		return -1;
	ssize_t n = write(fd, text, strlen(text));
	int e = errno;
	close(fd);
	errno = e;
	return n == (ssize_t)strlen(text) ? 0 : -1;
}

/* Reads `path` into buf; returns its length or -1. */
static int read_file(const char *path)
{
	int fd = open(path, O_RDONLY);
	if (fd < 0)
		return -1;
	ssize_t n = read(fd, buf, sizeof buf - 1);
	close(fd);
	if (n < 0)
		return -1;
	buf[n] = 0;
	return (int)n;
}

/* Whether buf is one map line, as Linux prints it. */
static int is_map(unsigned first, unsigned lower, unsigned count)
{
	char want[64];
	snprintf(want, sizeof want, "%10u %10u %10u\n", first, lower, count);
	return strcmp(buf, want) == 0;
}

static uid_t file_uid(void)
{
	struct stat st;
	return stat(file, &st) == 0 ? st.st_uid : (uid_t)-2;
}

static void ns_link(const char *name, char *out, size_t size)
{
	char path[64];
	snprintf(path, sizeof path, "/proc/self/ns/%s", name);
	ssize_t n = readlink(path, out, size - 1);
	out[n > 0 ? n : 0] = 0;
}

/* Whether /proc/self/ns/pid_for_children already names the new PID
 * namespace. Newer Linux names it as soon as it is unshared; older Linux
 * (and SegOS) leaves it unnamed (ENOENT) until its first process exists.
 * Either is fine: what matters is that it never names the caller's own. */
static int children_ns_ready(const char *current)
{
	char kids[64];
	ssize_t n = readlink("/proc/self/ns/pid_for_children", kids, sizeof kids - 1);
	if (n < 0)
		return errno == ENOENT;
	kids[n] = 0;
	return strcmp(kids, current) != 0;
}

static int in_child(void (*fn)(void))
{
	fflush(stdout);
	pid_t pid = fork();
	if (pid == 0) {
		fn();
		fflush(stdout);
		_exit(failures ? 1 : 0);
	}
	int status = 0;
	waitpid(pid, &status, 0);
	return status;
}

/* --- user namespaces ------------------------------------------------ */

static void initial(void)
{
	CHECK(read_file("/proc/self/uid_map") > 0 && is_map(0, 0, 4294967295u));
	CHECK(read_file("/proc/self/gid_map") > 0 && is_map(0, 0, 4294967295u));
	CHECK(read_file("/proc/self/setgroups") > 0 && strcmp(buf, "allow\n") == 0);
	CHECK(write_file("/proc/self/uid_map", "0 0 1") == -1 && errno == EPERM);
	/* A user or mount namespace cannot share filesystem state, a new
	 * namespace cannot share the thread group. */
	CHECK(syscall(SYS_clone, CLONE_NEWUSER | CLONE_FS | SIGCHLD, 0, 0, 0, 0) == -1 &&
	      errno == EINVAL);
	CHECK(syscall(SYS_clone, CLONE_NEWNS | CLONE_FS | SIGCHLD, 0, 0, 0, 0) == -1 &&
	      errno == EINVAL);
	CHECK(syscall(SYS_clone, CLONE_NEWPID | CLONE_THREAD | CLONE_SIGHAND | CLONE_VM, 0, 0, 0, 0) == -1 &&
	      errno == EINVAL);
}

static void user_ns(void)
{
	char before[64], after[64], line[64];
	ns_link("user", before, sizeof before);
	CHECK(unshare(CLONE_NEWUSER) == 0);
	ns_link("user", after, sizeof after);
	CHECK(strncmp(after, "user:[", 6) == 0 && strcmp(before, after) != 0);
	/* Nothing is mapped yet: every id is the overflow id. */
	CHECK(getuid() == 65534 && geteuid() == 65534 && getgid() == 65534);
	CHECK(file_uid() == 65534);
	CHECK(read_file("/proc/self/uid_map") == 0);
	CHECK(read_file("/proc/self/setgroups") > 0 && strcmp(buf, "allow\n") == 0);
	/* Only our own ids, and our group only once setgroups is denied. */
	snprintf(line, sizeof line, "0 %u 1", outer_gid);
	CHECK(write_file("/proc/self/gid_map", line) == -1 && errno == EPERM);
	CHECK(write_file("/proc/self/setgroups", "deny") == 0);
	CHECK(write_file("/proc/self/gid_map", line) == 0);
	CHECK(write_file("/proc/self/setgroups", "allow") == -1 && errno == EPERM);
	snprintf(line, sizeof line, "0 %u 2", outer_uid);
	CHECK(write_file("/proc/self/uid_map", line) == -1 && errno == EPERM);
	CHECK(write_file("/proc/self/uid_map", "0 0 x") == -1 && errno == EINVAL);
	snprintf(line, sizeof line, "0 %u 1\n", outer_uid);
	CHECK(write_file("/proc/self/uid_map", line) == 0);
	CHECK(write_file("/proc/self/uid_map", line) == -1 && errno == EPERM);
	/* Root inside; our file is root's. */
	CHECK(getuid() == 0 && geteuid() == 0 && getgid() == 0 && getegid() == 0);
	CHECK(file_uid() == 0);
	CHECK(read_file("/proc/self/uid_map") > 0 && is_map(0, outer_uid, 1));
	CHECK(read_file("/proc/self/gid_map") > 0 && is_map(0, outer_gid, 1));
	CHECK(read_file("/proc/self/setgroups") > 0 && strcmp(buf, "deny\n") == 0);
	CHECK(setgroups(0, NULL) == -1 && errno == EPERM);
	CHECK(setuid(0) == 0 && setgid(0) == 0 && setresuid(-1, 0, -1) == 0);
	CHECK(setuid(1) == -1 && errno == EINVAL);
	CHECK(chown(file, 0, 0) == 0);
	CHECK(chown(file, 7, -1) == -1 && errno == EINVAL);
}

/* The parent maps a child's namespace (as Chromium's browser process
 * does for its sandboxed children). */
static void mapped_from_outside(void)
{
	int ready[2], go[2];
	char c, path[64], line[64];
	if (pipe(ready) || pipe(go))
		return;
	fflush(stdout);
	pid_t pid = fork();
	if (pid == 0) {
		if (unshare(CLONE_NEWUSER) != 0)
			_exit(2);
		if (write(ready[1], "r", 1) != 1 || read(go[0], &c, 1) != 1)
			_exit(3);
		_exit(getuid() == 5 && geteuid() == 5 ? 0 : 4);
	}
	CHECK(read(ready[0], &c, 1) == 1);
	snprintf(path, sizeof path, "/proc/%d/uid_map", pid);
	snprintf(line, sizeof line, "5 %u 1", outer_uid);
	CHECK(write_file(path, line) == 0);
	CHECK(read_file(path) > 0 && is_map(5, outer_uid, 1));
	CHECK(write(go[1], "g", 1) == 1);
	int status = 0;
	CHECK(waitpid(pid, &status, 0) == pid && WIFEXITED(status) && WEXITSTATUS(status) == 0);
}

static int thread_go[2];

static void *waiter(void *arg)
{
	char c;
	if (read(thread_go[0], &c, 1) != 1)
		return NULL;
	return arg;
}

static void threaded(void)
{
	pthread_t t;
	if (pipe(thread_go))
		return;
	CHECK(pthread_create(&t, NULL, waiter, NULL) == 0);
	/* Only a single-threaded process can change its user namespace. */
	CHECK(unshare(CLONE_NEWUSER) == -1 && errno == EINVAL);
	CHECK(write(thread_go[1], "x", 1) == 1 && pthread_join(t, NULL) == 0);
}

/* --- PID namespaces -------------------------------------------------- */

/* The init's last child keeps this pipe's write end open; init starts
 * printing when a second byte arrives on `start` (after the parent's
 * lines, the one about the first byte included). */
static int held[2], start[2];

static void ns_init(void)
{
	char link[64], kids[64];
	int status;
	if (read(start[0], link, 1) != 1 || read(start[0], link, 1) != 1)
		return;
	CHECK(getpid() == 1 && getppid() == 0 && syscall(SYS_gettid) == 1);
	ns_link("pid", link, sizeof link);
	ns_link("pid_for_children", kids, sizeof kids);
	CHECK(strncmp(link, "pid:[", 5) == 0 && strcmp(link, kids) == 0);
	/* The process group and session are outside the namespace. */
	CHECK(getpgid(0) == 0 && getsid(0) == 0);
	CHECK(setsid() == 1 && getpgid(0) == 1 && getsid(0) == 1);
	/* Signals with the default action do not reach init from inside. */
	CHECK(kill(1, SIGTERM) == 0 && raise(SIGUSR1) == 0);
	CHECK(kill(1, 0) == 0 && kill(-1, 0) == -1 && errno == ESRCH);

	/* Its children are numbered from 2. */
	fflush(stdout);
	pid_t c = fork();
	if (c == 0)
		_exit(getpid() == 2 && getppid() == 1 ? 0 : 1);
	CHECK(c == 2 && waitpid(c, &status, 0) == 2 && WIFEXITED(status) &&
	      WEXITSTATUS(status) == 0);

	/* An orphan goes to init. */
	int p[2];
	if (pipe(p))
		return;
	fflush(stdout);
	pid_t mid = fork();
	if (mid == 0) {
		if (fork() == 0) {
			char ch;
			close(p[1]);
			if (read(p[0], &ch, 1) != 1)
				_exit(2);
			_exit(getppid() == 1 ? 0 : 1);
		}
		_exit(0);
	}
	CHECK(mid == 3 && waitpid(mid, &status, 0) == 3 && WIFEXITED(status));
	CHECK(write(p[1], "x", 1) == 1);
	CHECK(waitpid(-1, &status, 0) == 4 && WIFEXITED(status) && WEXITSTATUS(status) == 0);
	close(p[0]);
	close(p[1]);

	/* This one outlives init: it is killed when init exits. */
	fflush(stdout);
	pid_t sleeper = fork();
	if (sleeper == 0) {
		for (;;)
			pause();
	}
	close(held[1]);
	CHECK(sleeper == 5 && kill(5, 0) == 0);
}

static void pid_ns(void)
{
	char before[64], after[64], kids[64], path[64], theirs[64];
	pid_t me = getpid();
	pthread_t t;
	int status = 0;
	ns_link("pid", before, sizeof before);
	CHECK(unshare(CLONE_NEWUSER | CLONE_NEWPID) == 0);
	ns_link("pid", after, sizeof after);
	/* The caller stays where it is; its children go to the new one,
	 * which may not have a name until its first process exists. */
	CHECK(getpid() == me && strcmp(before, after) == 0);
	CHECK(children_ns_ready(after));
	CHECK(unshare(CLONE_NEWPID) == -1 && errno == EINVAL);
	/* Threads must stay in their process's PID namespace. */
	CHECK(pthread_create(&t, NULL, waiter, NULL) != 0);
	if (pipe(held) || pipe(start))
		return;
	fflush(stdout);
	pid_t init = fork();
	if (init == 0) {
		ns_init();
		fflush(stdout);
		_exit(failures ? 1 : 0);
	}
	close(held[1]);
	ns_link("pid_for_children", kids, sizeof kids);
	snprintf(path, sizeof path, "/proc/%d/ns/pid", init);
	ssize_t n = readlink(path, theirs, sizeof theirs - 1);
	theirs[n > 0 ? n : 0] = 0;
	CHECK(strcmp(kids, theirs) == 0 && strcmp(kids, after) != 0);
	/* From outside too, default-action signals other than SIGKILL and
	 * SIGSTOP do not reach it. */
	CHECK(init > 1 && kill(init, SIGUSR2) == 0);
	CHECK(write(start[1], "s", 1) == 1);
	failures += write(start[1], "g", 1) != 1;
	CHECK(waitpid(init, &status, 0) == init && WIFEXITED(status) && WEXITSTATUS(status) == 0);
	/* The rest of the namespace went with its init. */
	struct pollfd pfd = {held[0], POLLIN, 0};
	char c;
	CHECK(poll(&pfd, 1, 20000) == 1 && read(held[0], &c, 1) == 0);
	/* Nothing can start in it any more. */
	CHECK(fork() == -1 && errno == ENOMEM);
}

/* --- network namespaces ---------------------------------------------- */

static const char abstract_name[] = "\0segos-namespaces-test";

static int unix_socket_at(int (*op)(int, const struct sockaddr *, socklen_t))
{
	struct sockaddr_un a = {.sun_family = AF_UNIX};
	memcpy(a.sun_path, abstract_name, sizeof abstract_name - 1);
	int s = socket(AF_UNIX, SOCK_STREAM, 0);
	socklen_t len = offsetof(struct sockaddr_un, sun_path) + sizeof abstract_name - 1;
	if (op(s, (struct sockaddr *)&a, len) != 0) {
		int e = errno;
		close(s);
		errno = e;
		return -1;
	}
	return s;
}

static void net_ns(void)
{
	char before[64], after[64];
	struct sockaddr_in lo = {.sin_family = AF_INET, .sin_port = htons(9)};
	struct sockaddr_in any = {.sin_family = AF_INET};
	socklen_t len = sizeof any;
	lo.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
	ns_link("net", before, sizeof before);
	CHECK(unshare(CLONE_NEWUSER | CLONE_NEWNET) == 0);
	ns_link("net", after, sizeof after);
	CHECK(strncmp(after, "net:[", 5) == 0 && strcmp(before, after) != 0);
	/* Only a loopback interface, down: nothing to reach or bind. */
	int t = socket(AF_INET, SOCK_STREAM, 0);
	CHECK(t >= 0 && connect(t, (struct sockaddr *)&lo, sizeof lo) == -1 && errno == ENETUNREACH);
	close(t);
	int u = socket(AF_INET, SOCK_DGRAM, 0);
	CHECK(u >= 0 && sendto(u, "x", 1, 0, (struct sockaddr *)&lo, sizeof lo) == -1 &&
	      errno == ENETUNREACH);
	close(u);
	u = socket(AF_INET, SOCK_DGRAM, 0);
	CHECK(bind(u, (struct sockaddr *)&lo, sizeof lo) == 0 &&
	      getsockname(u, (struct sockaddr *)&any, &len) == 0 && any.sin_port == htons(9));
	close(u);
	/* The parent's abstract name is not here; this namespace can have
	 * its own. */
	CHECK(unix_socket_at(connect) == -1 && errno == ECONNREFUSED);
	int mine = unix_socket_at(bind);
	CHECK(mine >= 0 && listen(mine, 1) == 0);
	int c = unix_socket_at(connect);
	CHECK(c >= 0);
	close(c);
	close(mine);
}

static void net(void)
{
	int s = unix_socket_at(bind);
	CHECK(s >= 0 && listen(s, 1) == 0);
	int status = in_child(net_ns);
	CHECK(WIFEXITED(status) && WEXITSTATUS(status) == 0);
	close(s);
}

/* --- chroot and CLONE_FS --------------------------------------------- */

static char dir[] = "/tmp/nsXXXXXX";

/* fork() that shares the filesystem state with the parent. */
static pid_t fork_fs(void)
{
	fflush(stdout);
	return syscall(SYS_clone, CLONE_FS | SIGCHLD, 0, 0, 0, 0);
}

static void chroot_fs(void)
{
	char cwd[64], sub[80];
	struct stat a, b;
	int status;
	CHECK(unshare(CLONE_NEWUSER) == 0);
	/* A child sharing our filesystem state moves our working directory
	 * and sets our umask. */
	pid_t pid = fork_fs();
	if (pid == 0)
		_exit(chdir(dir) == 0 && umask(077) == 022 ? 0 : 1);
	CHECK(waitpid(pid, &status, 0) == pid && WIFEXITED(status) && WEXITSTATUS(status) == 0);
	CHECK(getcwd(cwd, sizeof cwd) && strcmp(cwd, dir) == 0 && umask(022) == 077);
	/* chroot: "/" is the directory, and ".." stops there. */
	snprintf(sub, sizeof sub, "%s/sub", dir);
	CHECK(mkdir(sub, 0755) == 0 && chroot(dir) == 0 && chdir("/") == 0);
	CHECK(stat("/sub", &a) == 0 && stat("/../sub", &b) == 0 && a.st_ino == b.st_ino);
	CHECK(stat("/f", &a) == 0 && stat("/tmp", &b) == -1 && errno == ENOENT);
	CHECK(rmdir("/sub") == 0);
}

/* Chromium's way into an empty root: a CLONE_FS child chroots into its
 * own /proc/self/fdinfo, which is empty once it is gone. */
static void chromium_chroot(void)
{
	int status;
	CHECK(unshare(CLONE_NEWUSER) == 0);
	pid_t pid = fork_fs();
	if (pid == 0)
		_exit(chroot("/proc/self/fdinfo/") == 0 && chdir("/") == 0 ? 0 : 1);
	CHECK(waitpid(pid, &status, 0) == pid && WIFEXITED(status) && WEXITSTATUS(status) == 0);
	CHECK(open("/etc/passwd", O_RDONLY) == -1 && errno == ESRCH);
}

/* --- mount namespaces ------------------------------------------------- */

static char mnt_dir[] = "/tmp/nsmntXXXXXX";
/* /proc/mounts has many lines on Linux: read all of it, not just a
 * screenful, before looking for our mount point. */
static char bigbuf[65536];

static int read_all(const char *path)
{
	int fd = open(path, O_RDONLY);
	if (fd < 0)
		return -1;
	size_t n = 0;
	ssize_t r;
	while (n < sizeof bigbuf - 1 && (r = read(fd, bigbuf + n, sizeof bigbuf - 1 - n)) > 0)
		n += (size_t)r;
	close(fd);
	bigbuf[n] = 0;
	return (int)n;
}

static void mnt_ns_child(int ready, int go)
{
	char before[64], after[64], c = 0;
	ns_link("mnt", before, sizeof before);
	CHECK(strncmp(before, "mnt:[", 5) == 0);
	CHECK(unshare(CLONE_NEWUSER | CLONE_NEWNS) == 0);
	ns_link("mnt", after, sizeof after);
	CHECK(strncmp(after, "mnt:[", 5) == 0 && strcmp(before, after) != 0);
	CHECK(mount("tmpfs", mnt_dir, "tmpfs", 0, "mode=750,size=1m") == 0);
	struct stat top;
	CHECK(stat(mnt_dir, &top) == 0 && (top.st_mode & 07777) == 0750);
	CHECK(read_all("/proc/self/mounts") > 0 && strstr(bigbuf, mnt_dir) != NULL);
	/* Hold the mount in place until the parent has looked at its own
	 * table and at ours through /proc/<pid>/mounts. */
	CHECK(ready >= 0);
	/* (Printed first: the parent prints once this arrives.) */
	if (write(ready, &c, 1) != 1) {
		printf("FAIL write(ready, &c, 1) == 1\n");
		failures++;
	}
	/* (Not printed: it races with the parent's next line. The exit
	 * status reports it.) */
	if (read(go, &c, 1) != 1)
		failures++;
}

static void mount_ns(void)
{
	int ready[2], go[2];
	char c = 0, path[64];

	CHECK(pipe(ready) == 0 && pipe(go) == 0);
	fflush(stdout);
	pid_t pid = fork();
	if (pid == 0) {
		close(ready[0]);
		close(go[1]);
		mnt_ns_child(ready[1], go[0]);
		fflush(stdout);
		_exit(failures ? 1 : 0);
	}
	close(ready[1]);
	close(go[0]);
	CHECK(pid > 0 && read(ready[0], &c, 1) == 1);
	/* The parent keeps the initial namespace: the child's mount is
	 * invisible in its own /proc/mounts, but visible through its pid. */
	CHECK(read_all("/proc/self/mounts") > 0 && strstr(bigbuf, mnt_dir) == NULL);
	snprintf(path, sizeof path, "/proc/%d/mounts", pid);
	CHECK(read_all(path) > 0 && strstr(bigbuf, mnt_dir) != NULL);
	CHECK(write(go[1], &c, 1) == 1);
	int status = 0;
	CHECK(waitpid(pid, &status, 0) == pid);
	CHECK(WIFEXITED(status) && WEXITSTATUS(status) == 0);
}

/* --- setns and namespace files ------------------------------------- */

#define NS_GET_USERNS 0xb701
#define NS_GET_PARENT 0xb702
#define NS_GET_NSTYPE 0xb703
#define NS_GET_OWNER_UID 0xb704
#ifndef CLONE_NEWCGROUP
#define CLONE_NEWCGROUP 0x02000000
#endif

static int open_ns(const char *name)
{
	char path[64];
	snprintf(path, sizeof path, "/proc/self/ns/%s", name);
	return open(path, O_RDONLY | O_CLOEXEC);
}

/* The inode number /proc/self/ns/<name> shows ("uts:[N]"). */
static unsigned long link_ino(const char *name)
{
	char l[64];
	ns_link(name, l, sizeof l);
	char *b = strchr(l, '[');
	return b ? strtoul(b + 1, NULL, 10) : 0;
}

static unsigned long fd_ino(int fd)
{
	struct stat st;
	return fstat(fd, &st) == 0 ? (unsigned long)st.st_ino : 1;
}

static int become_root(void)
{
	char line[64];
	if (unshare(CLONE_NEWUSER) != 0)
		return -1;
	snprintf(line, sizeof line, "0 %u 1", outer_uid);
	if (write_file("/proc/self/uid_map", line) != 0 ||
	    write_file("/proc/self/setgroups", "deny") != 0)
		return -1;
	snprintf(line, sizeof line, "0 %u 1", outer_gid);
	return write_file("/proc/self/gid_map", line);
}

static int host_is(const char *name)
{
	char h[64] = "";
	return gethostname(h, sizeof h) == 0 && strcmp(h, name) == 0;
}

/* Inside a PID namespace (pid 1): a namespace above it cannot be
 * joined, even its own creator's. */
static int above_fd = -1;

static void pid_below(void)
{
	CHECK(getpid() == 1);
	CHECK(setns(above_fd, CLONE_NEWPID) == -1 && errno == EINVAL);
}

static void pid_init(void)
{
	char a[64], b[64];
	above_fd = open_ns("pid");
	CHECK(above_fd >= 0 && unshare(CLONE_NEWPID) == 0);
	CHECK(in_child(pid_below) == 0);
	/* Back to its own namespace for later children. */
	CHECK(setns(above_fd, CLONE_NEWPID) == 0);
	ns_link("pid", a, sizeof a);
	ns_link("pid_for_children", b, sizeof b);
	CHECK(strcmp(a, b) == 0);
}

static void setns_child(void)
{
	int ready[2], go[2];
	char c, path[64];
	if (pipe(ready) || pipe(go))
		_exit(2);
	fflush(stdout);
	pid_t pid = fork();
	if (pid == 0) {
		if (unshare(CLONE_NEWUSER) != 0)
			_exit(2);
		if (write(ready[1], "r", 1) != 1 || read(go[0], &c, 1) != 1)
			_exit(3);
		_exit(0);
	}
	CHECK(read(ready[0], &c, 1) == 1);
	snprintf(path, sizeof path, "/proc/%d/ns/user", pid);
	int u = open(path, O_RDONLY);
	CHECK(u >= 0 && ioctl(u, NS_GET_NSTYPE) == CLONE_NEWUSER);
	CHECK(write(go[1], "g", 1) == 1);
	CHECK(waitpid(pid, NULL, 0) == pid);
	/* Its child's namespace, where it has every capability, outlives
	 * the child while the descriptor holds it. */
	CHECK(setns(u, CLONE_NEWUSER) == 0);
	CHECK(getuid() == 65534 && fd_ino(u) == link_ino("user"));
	close(u);
}

static void setns_test(void)
{
	struct stat st, proc;
	int uts0 = open_ns("uts"), user0 = open_ns("user"), ipc0 = open_ns("ipc");
	int mnt0 = open_ns("mnt"), net0 = open_ns("net"), cg0 = open_ns("cgroup");
	CHECK(uts0 >= 0 && user0 >= 0 && ipc0 >= 0 && mnt0 >= 0 && net0 >= 0 && cg0 >= 0);
	/* A namespace file: read-only, its inode number the namespace's, on
	 * a file system of its own. */
	CHECK(fstat(uts0, &st) == 0 && S_ISREG(st.st_mode) && (st.st_mode & 07777) == 0444);
	CHECK(st.st_ino == link_ino("uts") && fd_ino(user0) == link_ino("user"));
	CHECK(fd_ino(cg0) == link_ino("cgroup") && fd_ino(net0) == link_ino("net"));
	CHECK(stat("/proc/self", &proc) == 0 && proc.st_dev != st.st_dev);
	CHECK(fstat(ipc0, &proc) == 0 && proc.st_dev == st.st_dev);
	CHECK(stat("/proc/self/ns/ipc", &st) == 0 && st.st_ino == link_ino("ipc"));
	CHECK(read(uts0, buf, 1) == -1 && errno == EINVAL);
	CHECK(ioctl(uts0, NS_GET_NSTYPE) == CLONE_NEWUTS);
	CHECK(ioctl(cg0, NS_GET_NSTYPE) == CLONE_NEWCGROUP);
	CHECK(ioctl(mnt0, NS_GET_NSTYPE) == CLONE_NEWNS);
	CHECK(ioctl(uts0, NS_GET_PARENT) == -1 && errno == EINVAL);
	CHECK(ioctl(user0, NS_GET_PARENT) == -1 && errno == EPERM);
	int owner = ioctl(uts0, NS_GET_USERNS);
	CHECK(owner >= 0 && fd_ino(owner) == link_ino("user"));
	CHECK(fcntl(owner, F_GETFD) == FD_CLOEXEC);
	close(owner);
	CHECK(read_file("/proc/self/cgroup") > 0);
	/* Not a namespace file, a closed descriptor, the wrong kind, one's
	 * own user namespace. */
	int f = open("/proc/self/stat", O_RDONLY);
	CHECK(setns(f, 0) == -1 && errno == EINVAL);
	close(f);
	CHECK(setns(999, 0) == -1 && errno == EBADF);
	CHECK(setns(uts0, CLONE_NEWIPC) == -1 && errno == EINVAL);
	CHECK(setns(uts0, 1) == -1 && errno == EINVAL);
	CHECK(setns(user0, CLONE_NEWUSER) == -1 && errno == EINVAL);

	CHECK(become_root() == 0);
	/* Owned further up: out of reach. */
	CHECK(setns(uts0, CLONE_NEWUTS) == -1 && errno == EPERM);
	CHECK(setns(ipc0, 0) == -1 && errno == EPERM);
	CHECK(setns(mnt0, CLONE_NEWNS) == -1 && errno == EPERM);
	CHECK(setns(net0, CLONE_NEWNET) == -1 && errno == EPERM);
	CHECK(setns(cg0, CLONE_NEWCGROUP) == -1 && errno == EPERM);
	CHECK(setns(user0, CLONE_NEWUSER) == -1 && errno == EPERM);
	CHECK(ioctl(uts0, NS_GET_USERNS) == -1 && errno == EPERM);
	int user1 = open_ns("user");
	unsigned uid = 7;
	CHECK(ioctl(user1, NS_GET_OWNER_UID, &uid) == 0 && uid == 0);
	CHECK(ioctl(user1, NS_GET_PARENT) == -1 && errno == EPERM);
	CHECK(ioctl(uts0, NS_GET_OWNER_UID, &uid) == -1 && errno == EINVAL);

	/* UTS: two namespaces of our own, joined in turn. */
	CHECK(unshare(CLONE_NEWUTS) == 0 && sethostname("one", 3) == 0);
	int uts1 = open_ns("uts");
	CHECK(unshare(CLONE_NEWUTS) == 0 && sethostname("two", 3) == 0);
	int uts2 = open_ns("uts");
	CHECK(setns(uts1, CLONE_NEWUTS) == 0 && host_is("one"));
	CHECK(fd_ino(uts1) == link_ino("uts"));
	CHECK(setns(uts2, 0) == 0 && host_is("two"));
	owner = ioctl(uts1, NS_GET_USERNS);
	CHECK(owner >= 0 && fd_ino(owner) == fd_ino(user1));
	close(owner);

	/* IPC, network and cgroup namespaces. */
	CHECK(unshare(CLONE_NEWIPC | CLONE_NEWNET | CLONE_NEWCGROUP) == 0);
	int ipc1 = open_ns("ipc"), net1 = open_ns("net"), cg1 = open_ns("cgroup");
	CHECK(fd_ino(ipc1) != fd_ino(ipc0) && fd_ino(cg1) != fd_ino(cg0));
	CHECK(read_file("/proc/self/cgroup") > 0);
	CHECK(unshare(CLONE_NEWIPC | CLONE_NEWNET | CLONE_NEWCGROUP) == 0);
	CHECK(setns(ipc1, CLONE_NEWIPC) == 0 && fd_ino(ipc1) == link_ino("ipc"));
	CHECK(setns(net1, CLONE_NEWNET) == 0 && fd_ino(net1) == link_ino("net"));
	CHECK(setns(cg1, CLONE_NEWCGROUP) == 0 && fd_ino(cg1) == link_ino("cgroup"));

	/* Mount: joining one moves us to its root. */
	CHECK(unshare(CLONE_NEWNS) == 0);
	int mnt1 = open_ns("mnt");
	CHECK(unshare(CLONE_NEWNS) == 0 && chdir("/tmp") == 0);
	CHECK(setns(mnt1, CLONE_NEWNS) == 0 && fd_ino(mnt1) == link_ino("mnt"));
	CHECK(getcwd(buf, sizeof buf) && strcmp(buf, "/") == 0);

	/* User: a child's namespace. */
	setns_child();

	/* PID: our own namespace and the ones below it only (last: the
	 * namespace ends with its init). */
	CHECK(unshare(CLONE_NEWPID) == 0);
	CHECK(in_child(pid_init) == 0);
}

/* --- /proc mounted in a PID namespace ------------------------------- */

#include <dirent.h>

/* How many processes a proc mount at `dir` lists. */
static int count_pids(const char *d)
{
	DIR *dp = opendir(d);
	if (!dp)
		return -1;
	int n = 0;
	struct dirent *e;
	while ((e = readdir(dp)))
		n += e->d_name[0] >= '1' && e->d_name[0] <= '9';
	closedir(dp);
	return n;
}

static void proc_init(void)
{
	char path[128], l[32];
	int p[2];
	CHECK(getpid() == 1 && pipe(p) == 0);
	CHECK(unshare(CLONE_NEWNS) == 0);
	CHECK(mount("proc", mnt_dir, "proc", 0, NULL) == 0);
	snprintf(path, sizeof path, "%s/self", mnt_dir);
	ssize_t n = readlink(path, l, sizeof l - 1);
	l[n > 0 ? n : 0] = 0;
	CHECK(strcmp(l, "1") == 0);
	/* The system's /proc still numbers us as the system does. */
	n = readlink("/proc/self", l, sizeof l - 1);
	l[n > 0 ? n : 0] = 0;
	CHECK(n > 0 && strcmp(l, "1") != 0);
	CHECK(count_pids(mnt_dir) == 1);
	fflush(stdout);
	pid_t kid = fork();
	if (kid == 0) {
		char c;
		close(p[1]);
		_exit(read(p[0], &c, 1) == 0 ? 0 : 1);
	}
	CHECK(kid == 2 && count_pids(mnt_dir) == 2);
	snprintf(path, sizeof path, "%s/2/stat", mnt_dir);
	int fd = open(path, O_RDONLY);
	n = fd >= 0 ? read(fd, buf, sizeof buf - 1) : -1;
	buf[n > 0 ? n : 0] = 0;
	int pid = 0, ppid = 0;
	char state;
	CHECK(sscanf(buf, "%d (%*[^)]) %c %d", &pid, &state, &ppid) == 3 && pid == 2 && ppid == 1);
	close(fd);
	snprintf(path, sizeof path, "%s/2/status", mnt_dir);
	fd = open(path, O_RDONLY);
	n = fd >= 0 ? read(fd, buf, sizeof buf - 1) : -1;
	buf[n > 0 ? n : 0] = 0;
	CHECK(strstr(buf, "\nPid:\t2\n") && strstr(buf, "\nPPid:\t1\n"));
	close(fd);
	snprintf(path, sizeof path, "%s/2/task/2", mnt_dir);
	CHECK(access(path, F_OK) == 0);
	close(p[1]);
	CHECK(waitpid(kid, NULL, 0) == kid);
	CHECK(count_pids(mnt_dir) == 1);
	CHECK(umount(mnt_dir) == 0);
}

static void proc_mount(void)
{
	CHECK(become_root() == 0);
	CHECK(unshare(CLONE_NEWPID) == 0);
	CHECK(in_child(proc_init) == 0);
}

/* --- a sandbox as bubblewrap builds it ------------------------------- */

/* The mount of /proc/self/mountinfo at `path` (the last of several): its
 * directory in the file system, options and type, in buf. */
static int info_of(const char *path)
{
	static char all[65536];
	char where[256], root[64], opt[128], type[32];
	int fd = open("/proc/self/mountinfo", O_RDONLY), n = 0, found = 0;
	ssize_t r;
	if (fd < 0)
		return 0;
	while ((r = read(fd, all + n, sizeof all - 1 - n)) > 0)
		n += r;
	close(fd);
	all[n] = 0;
	for (char *l = strtok(all, "\n"); l; l = strtok(NULL, "\n")) {
		int id, up;
		unsigned major, minor;
		char *dash = strstr(l, " - ");
		if (!dash || sscanf(l, "%d %d %u:%u %63s %255s %127s", &id, &up,
				    &major, &minor, root, where, opt) != 7)
			return 0;
		if (sscanf(dash, " - %31s", type) != 1 || id == up)
			return 0;
		if (strcmp(where, path) == 0) {
			opt[2] = 0;
			snprintf(buf, sizeof buf, "%s %s %s", root, opt, type);
			found = 1;
		}
	}
	return found;
}

static int info_is(const char *path, const char *want)
{
	return info_of(path) && strcmp(buf, want) == 0;
}

static int fails(int r, int error)
{
	return r == -1 && errno == error;
}

static int put(const char *path, const char *text)
{
	int fd = open(path, O_CREAT | O_WRONLY | O_TRUNC, 0644);
	if (fd < 0)
		return -1;
	ssize_t n = write(fd, text, strlen(text));
	close(fd);
	return n == (ssize_t)strlen(text) ? 0 : -1;
}

static int holds(const char *path, const char *text)
{
	return read_file(path) >= 0 && strcmp(buf, text) == 0;
}

static int pivot(const char *new, const char *old)
{
	return (int)syscall(SYS_pivot_root, new, old);
}

/* Opens `path` from `at` with openat2's `resolve`; whether that is the
 * file or directory `want`. */
static int opens(int at, const char *path, uint64_t resolve, const char *want)
{
	uint64_t how[3] = { O_PATH | O_CLOEXEC, 0, resolve };
	struct stat a, b;
	int fd = (int)syscall(437, at, path, how, sizeof how);
	if (fd < 0)
		return 0;
	int r = fstat(fd, &a) == 0 && stat(want, &b) == 0 && a.st_ino == b.st_ino && a.st_dev == b.st_dev;
	close(fd);
	return r;
}

static int refused(int at, const char *path, uint64_t resolve, int error)
{
	uint64_t how[3] = { O_PATH | O_CLOEXEC, 0, resolve };
	return fails((int)syscall(437, at, path, how, sizeof how), error);
}

/* openat2 in /new, with /new/dir a mount: /new/up -> /dir/sub,
 * /new/dir/away -> ../../src, /new/here -> dir. */
static void limits(void)
{
	enum { NO_XDEV = 1, NO_MAGICLINKS = 2, NO_SYMLINKS = 4, BENEATH = 8, IN_ROOT = 16 };
	char magic[64], name[128];
	int at = open("/new", O_PATH | O_CLOEXEC), src = open("/src", O_PATH | O_CLOEXEC);
	CHECK(at >= 0 && src >= 0 && symlink("/dir/sub", "/new/up") == 0);
	CHECK(symlink("../../src", "/src/away") == 0 && symlink("dir", "/new/here") == 0);
	snprintf(magic, sizeof magic, "/proc/self/fd/%d", src);
	CHECK(opens(at, "dir/sub", 0, "/src/sub") && opens(at, "/src", 0, "/src"));
	CHECK(opens(at, magic, 0, "/src"));
	CHECK(opens(at, "/", IN_ROOT, "/new") && opens(at, "/../..", IN_ROOT, "/new"));
	CHECK(opens(at, "up", IN_ROOT, "/src/sub") && opens(at, "/dir/../here/sub", IN_ROOT, "/src/sub"));
	CHECK(refused(at, "/dir/away", IN_ROOT, ENOENT));
	CHECK(refused(at, "/", BENEATH, EXDEV) && refused(at, "..", BENEATH, EXDEV));
	CHECK(refused(at, "up", BENEATH, EXDEV) && refused(at, "dir/away", BENEATH, EXDEV));
	CHECK(opens(at, "here/sub/..", BENEATH, "/src"));
	CHECK(refused(at, "here/sub", NO_SYMLINKS, ELOOP) && opens(at, "dir/sub", NO_SYMLINKS, "/src/sub"));
	CHECK(refused(at, magic, NO_MAGICLINKS, ELOOP) && opens(at, "here", NO_MAGICLINKS, "/src"));
	CHECK(refused(at, "dir/sub", NO_XDEV, EXDEV) && opens(at, "here/..", 0, "/new"));
	CHECK(refused(at, "dir", 64, EINVAL) && refused(at, "dir", BENEATH | IN_ROOT, EINVAL));
	uint64_t how[4] = { O_CREAT | O_WRONLY | O_CLOEXEC, 0600, IN_ROOT, 0 };
	int fd = (int)syscall(437, at, "/made", how, sizeof how);
	CHECK(fd >= 0 && access("/new/made", F_OK) == 0);
	snprintf(magic, sizeof magic, "/proc/self/fd/%d", fd);
	ssize_t n = readlink(magic, name, sizeof name - 1);
	name[n > 0 ? n : 0] = 0;
	CHECK(strcmp(name, "/new/made") == 0 && close(fd) == 0 && unlink("/new/made") == 0);
	how[3] = 1;
	CHECK(fails((int)syscall(437, at, "/", how, sizeof how), E2BIG));
	CHECK(fails((int)syscall(437, at, "/", how, 16), EINVAL));
	how[0] = O_RDONLY;
	CHECK(fails((int)syscall(437, at, "/", how, 24), EINVAL));

	/* Mounted by descriptor, as bubblewrap does, and made read-only. */
	uint64_t attr[4] = { 1 | 2 | 4, 0, 0, 0 };
	char from[64], to[64];
	CHECK(mkdir("/new/again", 0755) == 0);
	int put_at = open("/new/again", O_PATH | O_NOFOLLOW | O_CLOEXEC);
	snprintf(from, sizeof from, "/proc/self/fd/%d", src);
	snprintf(to, sizeof to, "/proc/self/fd/%d", put_at);
	CHECK(mount(from, to, NULL, MS_BIND | MS_REC, NULL) == 0);
	fd = open("/new/again", O_PATH | O_CLOEXEC);
	CHECK(syscall(442, fd, "", 0x1000 | 0x8000, attr, sizeof attr) == 0);
	CHECK(info_is("/new/again", "/src ro tmpfs"));
	CHECK(fails(put("/new/again/x", "x"), EROFS) && put("/src/x", "x") == 0 && unlink("/src/x") == 0);
	attr[0] = 0, attr[1] = 1;
	CHECK(syscall(442, fd, "", 0x1000, attr, sizeof attr) == 0);
	CHECK(info_is("/new/again", "/src rw tmpfs"));
	CHECK(fails((int)syscall(442, src, "", 0x1000, attr, sizeof attr), EINVAL));
	attr[1] = 1ull << 40;
	CHECK(fails((int)syscall(442, fd, "", 0x1000, attr, sizeof attr), EINVAL));
	close(fd), close(put_at), close(at), close(src);
	CHECK(fails(rmdir("/new/again"), EBUSY) && fails(rename("/new/again", "/new/b"), EBUSY));
	CHECK(umount("/new/again") == 0 && rmdir("/new/again") == 0);
}

/* What is mounted belongs to the place it was mounted at, not to every
 * other place that shows the same directory. */
static void places(void)
{
	char at[128], name[64];
	CHECK(mkdir("/tree", 0755) == 0 && mkdir("/tree/a", 0755) == 0 && mkdir("/tree/a/b", 0755) == 0);
	CHECK(mkdir("/tree/in", 0755) == 0 && mkdir("/copy", 0755) == 0 && mkdir("/deep", 0755) == 0);
	CHECK(put("/tree/a/f", "tree") == 0);
	CHECK(mount("tmpfs", "/tree/in", "tmpfs", 0, NULL) == 0 && put("/tree/in/x", "in") == 0);
	CHECK(mount("/tree", "/copy", NULL, MS_BIND, NULL) == 0);
	CHECK(mount("/tree", "/deep", NULL, MS_BIND | MS_REC, NULL) == 0);

	/* Mounts inside come along only if asked. */
	CHECK(fails(access("/copy/in/x", F_OK), ENOENT) && !info_of("/copy/in"));
	CHECK(holds("/deep/in/x", "in") && info_is("/deep/in", "/ rw tmpfs"));

	/* A mount over one leaves the others as they are. */
	CHECK(mount("tmpfs", "/copy/a", "tmpfs", 0, NULL) == 0);
	CHECK(fails(access("/copy/a/f", F_OK), ENOENT));
	CHECK(holds("/tree/a/f", "tree") && holds("/deep/a/f", "tree"));
	CHECK(put("/copy/a/g", "copy") == 0 && fails(access("/tree/a/g", F_OK), ENOENT));

	/* A directory knows by which way it was reached. */
	CHECK(chdir("/deep/a/b") == 0 && getcwd(at, sizeof at) && strcmp(at, "/deep/a/b") == 0);
	CHECK(chdir("..") == 0 && holds("f", "tree"));
	CHECK(chdir("../../copy/a") == 0 && holds("g", "copy"));
	CHECK(getcwd(at, sizeof at) && strcmp(at, "/copy/a") == 0);
	CHECK(chdir("..") == 0 && getcwd(at, sizeof at) && strcmp(at, "/copy") == 0);
	int fd = open("/copy", O_PATH | O_CLOEXEC);
	snprintf(name, sizeof name, "/proc/self/fd/%d", fd);
	ssize_t n = readlink(name, at, sizeof at - 1);
	at[n > 0 ? n : 0] = 0;
	CHECK(strcmp(at, "/copy") == 0);
	strcat(name, "/a/g");
	CHECK(holds(name, "copy") && fails(openat(fd, "in/x", O_RDONLY), ENOENT));
	close(fd);

	/* Read-only in one place alone. */
	CHECK(mount("none", "/deep", NULL, MS_BIND | MS_REMOUNT | MS_RDONLY, NULL) == 0);
	CHECK(fails(put("/deep/a/f", "x"), EROFS) && put("/tree/a/f", "x") == 0 && holds("/deep/a/f", "x"));

	CHECK(chdir("/") == 0 && umount("/copy/a") == 0 && umount("/copy") == 0);
	CHECK(umount2("/deep", MNT_DETACH) == 0 && holds("/tree/in/x", "in"));
	CHECK(umount("/tree/in") == 0 && fails(access("/tree/in/x", F_OK), ENOENT));
}

/* A child finds itself behind the same "/". */
static void proc_seen(void)
{
	CHECK(access("/dir/sub", F_OK) == 0 && access("/src", F_OK) == -1);
}

static void sandbox(void)
{
	char at[128], real[PATH_MAX];
	CHECK(fails(pivot("/", "/"), EPERM) || outer_uid == 0);
	CHECK(become_root() == 0 && unshare(CLONE_NEWNS) == 0);
	CHECK(mount(NULL, "/", NULL, MS_REC | MS_SLAVE, NULL) == 0);
	CHECK(mount("tmpfs", mnt_dir, "tmpfs", MS_NOSUID | MS_NODEV, NULL) == 0);
	CHECK(realpath(mnt_dir, real) && info_is(real, "/ rw tmpfs"));
	CHECK(chdir(mnt_dir) == 0);
	CHECK(mkdir("src", 0755) == 0 && mkdir("src/sub", 0755) == 0);
	CHECK(put("src/sub/f", "one") == 0 && put("file", "two") == 0);
	CHECK(mkdir("new", 0755) == 0 && mkdir("old", 0755) == 0);

	/* A new "/" must be a mount, and the old one's place inside it. */
	CHECK(fails(pivot("new", "new"), EINVAL));
	CHECK(mount("new", "new", NULL, MS_BIND | MS_REC, NULL) == 0);
	CHECK(fails(pivot("new", "old"), EINVAL));
	CHECK(fails(pivot("file", "old"), ENOTDIR));

	CHECK(pivot(mnt_dir, "old") == 0);
	CHECK(getcwd(at, sizeof at) && strcmp(at, "/") == 0);
	CHECK(chdir("/") == 0 && access("/old/proc/self", F_OK) == 0);
	CHECK(mkdir("/proc", 0755) == 0);
	CHECK(mount("/old/proc", "/proc", NULL, MS_BIND | MS_REC, NULL) == 0);
	CHECK(info_is("/", "/ rw tmpfs") && info_is("/new", "/new rw tmpfs"));
	CHECK(info_of("/old") && !info_of(real));

	/* A directory, read-only, and a single file. */
	CHECK(mkdir("/new/dir", 0755) == 0 && put("/new/one file", "") == 0);
	CHECK(mount("/src", "/new/dir", NULL, MS_BIND | MS_REC, NULL) == 0);
	CHECK(info_is("/new/dir", "/src rw tmpfs"));
	CHECK(mount("none", "/new/dir", NULL, MS_BIND | MS_REMOUNT | MS_RDONLY | MS_NOSUID | MS_NODEV, NULL) == 0);
	CHECK(info_is("/new/dir", "/src ro tmpfs"));
	CHECK(fails(mount("/src", "/new/one file", NULL, MS_BIND, NULL), ENOTDIR));
	CHECK(fails(mount("/file", "/new/dir", NULL, MS_BIND, NULL), ENOTDIR));
	CHECK(mount("/file", "/new/one file", NULL, MS_BIND, NULL) == 0);
	CHECK(info_is("/new/one\\040file", "/file rw tmpfs"));
	CHECK(holds("/new/one file", "two"));
	CHECK(put("/new/one file", "three") == 0 && holds("/file", "three"));
	CHECK(fails(unlink("/new/one file"), EBUSY));

	/* Read-only through the mount alone. */
	CHECK(holds("/new/dir/sub/f", "one"));
	CHECK(fails(put("/new/dir/sub/f", "x"), EROFS));
	CHECK(fails(put("/new/dir/sub/g", "x"), EROFS));
	CHECK(fails(unlink("/new/dir/sub/f"), EROFS));
	CHECK(fails(rename("/new/dir/sub/f", "/new/dir/sub/g"), EROFS));
	CHECK(fails(chmod("/new/dir/sub/f", 0600), EROFS));
	CHECK(fails(truncate("/new/dir/sub/f", 0), EROFS));
	CHECK(put("/src/sub/f", "four") == 0 && holds("/new/dir/sub/f", "four"));

	limits();
	places();

	/* An open file by its descriptor alone. */
	int f = open("/file", O_WRONLY);
	struct stat st;
	CHECK(syscall(452, f, "", 0640, 0x1000) == 0);
	CHECK(fstat(f, &st) == 0 && (st.st_mode & 07777) == 0640 && close(f) == 0);

	/* A device by its descriptor, where there is no /dev. */
	int null = open("/old/dev/null", O_PATH | O_CLOEXEC);
	snprintf(at, sizeof at, "/proc/self/fd/%d", null);
	CHECK(put("/new/null", "") == 0 && mount(at, "/new/null", NULL, MS_BIND, NULL) == 0);
	CHECK(put("/new/null", "x") == 0 && holds("/new/null", "") && info_of("/new/null"));
	CHECK(umount("/new/null") == 0 && unlink("/new/null") == 0 && close(null) == 0);

	/* The old "/" goes, with all that is mounted in it. */
	CHECK(mount("tmpfs", "/old/tmp", "tmpfs", 0, NULL) == 0);
	CHECK(fails(umount("/old"), EBUSY));
	CHECK(umount2("/old", MNT_DETACH) == 0);
	CHECK(fails(access("/old/proc", F_OK), ENOENT) && !info_of("/old"));

	/* And once more, onto itself. */
	CHECK(mkdir("/new/proc", 0755) == 0);
	CHECK(mount("/proc", "/new/proc", NULL, MS_BIND | MS_REC, NULL) == 0);
	int before = open("/", O_DIRECTORY | O_RDONLY | O_CLOEXEC);
	CHECK(before >= 0 && chdir("/new") == 0);
	CHECK(pivot(".", ".") == 0);
	CHECK(fchdir(before) == 0 && umount2(".", MNT_DETACH) == 0);
	CHECK(chdir("/") == 0 && close(before) == 0);
	CHECK(getcwd(at, sizeof at) && strcmp(at, "/") == 0);
	CHECK(fails(access("/src", F_OK), ENOENT));
	CHECK(fails(access("/../src", F_OK), ENOENT));
	CHECK(holds("/dir/sub/f", "four") && holds("/one file", "three"));
	CHECK(info_is("/", "/new rw tmpfs") && info_is("/dir", "/src ro tmpfs"));
	CHECK(info_of("/proc") && !info_of("/new"));
	CHECK(umount("/one file") == 0 && holds("/one file", ""));
	CHECK(unlink("/one file") == 0);
	CHECK(in_child(proc_seen) == 0);
}

int main(void)
{
	setvbuf(stdout, NULL, _IOLBF, 0);
	outer_uid = getuid();
	outer_gid = getgid();
	if (!mkdtemp(dir) || !mkdtemp(mnt_dir))
		return 2;
	snprintf(file, sizeof file, "%s/f", dir);
	close(open(file, O_CREAT | O_WRONLY, 0644));
	int status;
	section("initial namespaces");
	initial();
	section("user namespace");
	status = in_child(user_ns);
	CHECK(WIFEXITED(status) && WEXITSTATUS(status) == 0);
	section("mapped from outside");
	mapped_from_outside();
	section("threads");
	status = in_child(threaded);
	CHECK(WIFEXITED(status) && WEXITSTATUS(status) == 0);
	section("pid namespace");
	status = in_child(pid_ns);
	CHECK(WIFEXITED(status) && WEXITSTATUS(status) == 0);
	section("network namespace");
	net();
	section("mount namespace");
	mount_ns();
	section("chroot and CLONE_FS");
	status = in_child(chroot_fs);
	CHECK(WIFEXITED(status) && WEXITSTATUS(status) == 0);
	status = in_child(chromium_chroot);
	CHECK(WIFEXITED(status) && WEXITSTATUS(status) == 0);
	section("setns");
	status = in_child(setns_test);
	CHECK(WIFEXITED(status) && WEXITSTATUS(status) == 0);
	section("proc in a pid namespace");
	status = in_child(proc_mount);
	CHECK(WIFEXITED(status) && WEXITSTATUS(status) == 0);
	section("a sandbox");
	status = in_child(sandbox);
	CHECK(WIFEXITED(status) && WEXITSTATUS(status) == 0);
	unlink(file);
	rmdir(dir);
	rmdir(mnt_dir);
	printf("%s\n", failures ? "FAILED" : "PASSED");
	return failures ? 1 : 0;
}
