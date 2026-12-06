/*
 * Phase 8 conformance test: capabilities, as browser sandboxes use them.
 * capget and capset (versions, the subset rules), the bounding and
 * ambient sets through prctl, /proc/<pid>/status, the operations that
 * stop working once CAP_SYS_ADMIN or CAP_SYS_CHROOT is dropped (new
 * namespaces, sethostname, mount, chroot, a seccomp filter without
 * no_new_privs), a new user namespace giving every capability back, and
 * what execve leaves (root in its user namespace or not). Everything
 * runs as root of a user namespace of its own, so the output is the same
 * whoever runs it. `cargo xtask test` runs it on Linux and on SegOS;
 * both must print exactly caps.expected and exit with 0.
 */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <sched.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mount.h>
#include <sys/prctl.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

/* musl has no <linux/capability.h>, <linux/filter.h> or
 * <linux/seccomp.h>: what is used of them, as Linux defines it. */
#define _LINUX_CAPABILITY_VERSION_1 0x19980330
#define _LINUX_CAPABILITY_VERSION_3 0x20080522
#define CAP_CHOWN 0
#define CAP_KILL 5
#define CAP_SETPCAP 8
#define CAP_SYS_CHROOT 18
#define CAP_SYS_ADMIN 21
struct __user_cap_header_struct {
	uint32_t version;
	int pid;
};
struct __user_cap_data_struct {
	uint32_t effective, permitted, inheritable;
};
struct sock_filter {
	uint16_t code;
	uint8_t jt, jf;
	uint32_t k;
};
struct sock_fprog {
	unsigned short len;
	struct sock_filter *filter;
};
#define BPF_RET 0x06
#define BPF_K 0x00
#define BPF_STMT(code, k) {(uint16_t)(code), 0, 0, (k)}
#define SECCOMP_MODE_FILTER 2
#define SECCOMP_RET_ALLOW 0x7fff0000U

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

#define FULL 0x1ffffffffffULL
#define BIT(c) (1ULL << (c))

static char buf[4096];
static char tmp[] = "/tmp/capsXXXXXX";

static int write_file(const char *path, const char *text)
{
	int fd = open(path, O_WRONLY);
	if (fd < 0)
		return -1;
	ssize_t n = write(fd, text, strlen(text));
	close(fd);
	return n == (ssize_t)strlen(text) ? 0 : -1;
}

static int become_root(void)
{
	char line[64];
	unsigned uid = getuid(), gid = getgid();
	if (unshare(CLONE_NEWUSER) != 0)
		return -1;
	snprintf(line, sizeof line, "0 %u 1", uid);
	if (write_file("/proc/self/uid_map", line) != 0 ||
	    write_file("/proc/self/setgroups", "deny") != 0)
		return -1;
	snprintf(line, sizeof line, "0 %u 1", gid);
	return write_file("/proc/self/gid_map", line);
}

struct sets {
	unsigned long long e, p, i;
};

static int get(struct sets *s)
{
	struct __user_cap_header_struct h = {_LINUX_CAPABILITY_VERSION_3, 0};
	struct __user_cap_data_struct d[2];
	if (syscall(SYS_capget, &h, d) != 0)
		return -1;
	s->e = d[0].effective | (unsigned long long)d[1].effective << 32;
	s->p = d[0].permitted | (unsigned long long)d[1].permitted << 32;
	s->i = d[0].inheritable | (unsigned long long)d[1].inheritable << 32;
	return 0;
}

static int set(unsigned long long e, unsigned long long p, unsigned long long i)
{
	struct __user_cap_header_struct h = {_LINUX_CAPABILITY_VERSION_3, 0};
	struct __user_cap_data_struct d[2] = {
		{(unsigned)e, (unsigned)p, (unsigned)i},
		{(unsigned)(e >> 32), (unsigned)(p >> 32), (unsigned)(i >> 32)},
	};
	return syscall(SYS_capset, &h, d);
}

static int is(unsigned long long e, unsigned long long p, unsigned long long i)
{
	struct sets s;
	return get(&s) == 0 && s.e == e && s.p == p && s.i == i;
}

/* The value of /proc/self/status's `name` line. */
static unsigned long long status(const char *name)
{
	int fd = open("/proc/self/status", O_RDONLY);
	ssize_t n = fd >= 0 ? read(fd, buf, sizeof buf - 1) : -1;
	close(fd);
	buf[n > 0 ? n : 0] = 0;
	char key[32];
	snprintf(key, sizeof key, "\n%s:\t", name);
	char *at = strstr(buf, key);
	return at ? strtoull(at + strlen(key), NULL, 16) : 0xdead;
}

static int ambient(int op, int cap)
{
	return prctl(PR_CAP_AMBIENT, op, cap, 0, 0);
}

static int filter(void)
{
	struct sock_filter allow = BPF_STMT(BPF_RET | BPF_K, SECCOMP_RET_ALLOW);
	struct sock_fprog prog = {1, &allow};
	return prctl(PR_SET_SECCOMP, SECCOMP_MODE_FILTER, &prog, 0, 0);
}

/* Runs this program again with `arg`; returns its exit status. */
static int reexec(const char *arg)
{
	fflush(stdout);
	pid_t pid = fork();
	if (pid == 0) {
		execl("/proc/self/exe", "caps", arg, (char *)NULL);
		_exit(127);
	}
	int st = 0;
	waitpid(pid, &st, 0);
	return WIFEXITED(st) ? WEXITSTATUS(st) : 128;
}

static void versions(void)
{
	struct __user_cap_header_struct h = {0x12345678, 0};
	struct __user_cap_data_struct d[2];
	/* An unknown version: the preferred one comes back. */
	CHECK(syscall(SYS_capget, &h, NULL) == 0 && h.version == _LINUX_CAPABILITY_VERSION_3);
	h.version = 1;
	CHECK(syscall(SYS_capget, &h, d) == -1 && errno == EINVAL &&
	      h.version == _LINUX_CAPABILITY_VERSION_3);
	h.version = 1;
	CHECK(syscall(SYS_capset, &h, d) == -1 && errno == EINVAL);
	/* Version 1: one 32-bit word per set. */
	memset(d, 0x55, sizeof d);
	h.version = _LINUX_CAPABILITY_VERSION_1;
	CHECK(syscall(SYS_capget, &h, d) == 0 && d[0].effective == 0xffffffffu &&
	      d[1].effective == 0x55555555u);
	h.version = _LINUX_CAPABILITY_VERSION_3;
	h.pid = getpid();
	CHECK(syscall(SYS_capget, &h, d) == 0 && d[1].permitted == 0x1ff);
	h.pid = -1;
	CHECK(syscall(SYS_capget, &h, d) == -1 && errno == EINVAL);
	h.pid = getppid();
	CHECK(syscall(SYS_capset, &h, d) == -1 && errno == EPERM);
}

static void sets(void)
{
	CHECK(is(FULL, FULL, 0));
	CHECK(status("CapEff") == FULL && status("CapPrm") == FULL);
	CHECK(status("CapBnd") == FULL && status("CapInh") == 0 && status("CapAmb") == 0);
	CHECK(prctl(PR_CAPBSET_READ, CAP_SYS_ADMIN, 0, 0, 0) == 1);
	CHECK(prctl(PR_CAPBSET_READ, 41, 0, 0, 0) == -1 && errno == EINVAL);
	/* Effective within permitted; permitted never grows. */
	CHECK(set(FULL, FULL & ~BIT(CAP_CHOWN), 0) == -1 && errno == EPERM);
	CHECK(set(FULL & ~BIT(CAP_CHOWN), FULL & ~BIT(CAP_CHOWN), 0) == 0);
	CHECK(set(FULL, FULL, 0) == -1 && errno == EPERM);
	CHECK(is(FULL & ~BIT(CAP_CHOWN), FULL & ~BIT(CAP_CHOWN), 0));
	/* Inheritable: anything in the bounding set while CAP_SETPCAP is
	 * effective (before the call), otherwise only what is permitted. */
	unsigned long long kp = BIT(CAP_KILL) | BIT(CAP_SETPCAP);
	CHECK(set(BIT(CAP_KILL), kp, BIT(CAP_CHOWN)) == 0);
	CHECK(is(BIT(CAP_KILL), kp, BIT(CAP_CHOWN)));
	CHECK(set(BIT(CAP_KILL), kp, BIT(CAP_CHOWN) | BIT(CAP_SYS_ADMIN)) == -1 && errno == EPERM);
	CHECK(set(BIT(CAP_KILL), kp, BIT(CAP_CHOWN) | BIT(CAP_KILL)) == 0);
	CHECK(set(BIT(CAP_SETPCAP), kp, BIT(CAP_SYS_ADMIN)) == -1 && errno == EPERM);
	CHECK(set(BIT(CAP_SETPCAP), kp, BIT(CAP_KILL)) == 0);
	CHECK(set(BIT(CAP_SETPCAP), kp, BIT(CAP_KILL) | BIT(CAP_SYS_ADMIN)) == 0);
	CHECK(is(BIT(CAP_SETPCAP), kp, BIT(CAP_KILL) | BIT(CAP_SYS_ADMIN)));
	CHECK(status("CapInh") == (BIT(CAP_KILL) | BIT(CAP_SYS_ADMIN)));
}

static void ambient_and_bounding(void)
{
	CHECK(set(BIT(CAP_SETPCAP), BIT(CAP_SETPCAP) | BIT(CAP_KILL), 0) == 0);
	/* Raised only when permitted and inheritable. */
	CHECK(ambient(PR_CAP_AMBIENT_RAISE, CAP_KILL) == -1 && errno == EPERM);
	CHECK(set(BIT(CAP_SETPCAP), BIT(CAP_SETPCAP) | BIT(CAP_KILL), BIT(CAP_KILL)) == 0);
	CHECK(ambient(PR_CAP_AMBIENT_RAISE, CAP_KILL) == 0);
	CHECK(ambient(PR_CAP_AMBIENT_IS_SET, CAP_KILL) == 1);
	CHECK(ambient(PR_CAP_AMBIENT_IS_SET, CAP_CHOWN) == 0);
	CHECK(status("CapAmb") == BIT(CAP_KILL));
	CHECK(ambient(PR_CAP_AMBIENT_RAISE, CAP_CHOWN) == -1 && errno == EPERM);
	CHECK(ambient(PR_CAP_AMBIENT_IS_SET, 99) == -1 && errno == EINVAL);
	CHECK(prctl(PR_CAP_AMBIENT, PR_CAP_AMBIENT_CLEAR_ALL, 1, 0, 0) == -1 && errno == EINVAL);
	CHECK(prctl(PR_CAP_AMBIENT, 9, 0, 0, 0) == -1 && errno == EINVAL);
	/* Losing the inheritable bit loses the ambient one. */
	CHECK(set(BIT(CAP_SETPCAP), BIT(CAP_SETPCAP) | BIT(CAP_KILL), 0) == 0);
	CHECK(ambient(PR_CAP_AMBIENT_IS_SET, CAP_KILL) == 0);
	CHECK(set(BIT(CAP_SETPCAP), BIT(CAP_SETPCAP) | BIT(CAP_KILL), BIT(CAP_KILL)) == 0);
	CHECK(ambient(PR_CAP_AMBIENT_RAISE, CAP_KILL) == 0);
	CHECK(ambient(PR_CAP_AMBIENT_LOWER, CAP_KILL) == 0 &&
	      ambient(PR_CAP_AMBIENT_IS_SET, CAP_KILL) == 0);
	CHECK(ambient(PR_CAP_AMBIENT_RAISE, CAP_KILL) == 0);
	CHECK(prctl(PR_CAP_AMBIENT, PR_CAP_AMBIENT_CLEAR_ALL, 0, 0, 0) == 0 &&
	      status("CapAmb") == 0);
	/* The bounding set: dropping needs CAP_SETPCAP. */
	CHECK(prctl(PR_CAPBSET_DROP, CAP_CHOWN, 0, 0, 0) == 0);
	CHECK(prctl(PR_CAPBSET_READ, CAP_CHOWN, 0, 0, 0) == 0);
	CHECK(status("CapBnd") == (FULL & ~BIT(CAP_CHOWN)));
	CHECK(prctl(PR_CAPBSET_DROP, 41, 0, 0, 0) == -1 && errno == EINVAL);
	CHECK(set(0, BIT(CAP_SETPCAP), 0) == 0);
	CHECK(prctl(PR_CAPBSET_DROP, CAP_KILL, 0, 0, 0) == -1 && errno == EPERM);
	CHECK(prctl(PR_SET_SECUREBITS, 0, 0, 0, 0) == -1 && errno == EPERM);
	CHECK(prctl(PR_GET_SECUREBITS, 0, 0, 0, 0) == 0);
	CHECK(prctl(PR_SET_KEEPCAPS, 1, 0, 0, 0) == 0 && prctl(PR_GET_KEEPCAPS, 0, 0, 0, 0) == 1);
	CHECK(prctl(PR_SET_KEEPCAPS, 2, 0, 0, 0) == -1 && errno == EINVAL);
}

static void dropped(void)
{
	/* Namespaces of our own first, then CAP_SYS_ADMIN and
	 * CAP_SYS_CHROOT out of the effective set. */
	CHECK(unshare(CLONE_NEWUTS | CLONE_NEWNS) == 0);
	CHECK(set(FULL & ~(BIT(CAP_SYS_ADMIN) | BIT(CAP_SYS_CHROOT)), FULL, 0) == 0);
	CHECK(sethostname("x", 1) == -1 && errno == EPERM);
	CHECK(unshare(CLONE_NEWUTS) == -1 && errno == EPERM);
	CHECK(unshare(CLONE_NEWIPC) == -1 && errno == EPERM);
	CHECK(mount("tmpfs", tmp, "tmpfs", 0, NULL) == -1 && errno == EPERM);
	CHECK(chroot("/") == -1 && errno == EPERM);
	CHECK(filter() == -1 && errno == EACCES);
	/* Still permitted: back in the effective set, it works again. */
	CHECK(set(FULL, FULL, 0) == 0);
	CHECK(sethostname("y", 1) == 0);
	CHECK(mount("tmpfs", tmp, "tmpfs", 0, NULL) == 0 && umount(tmp) == 0);
	CHECK(chroot("/") == 0);
	/* A new user namespace gives everything back, whatever was
	 * dropped before. */
	CHECK(set(0, 0, 0) == 0 && is(0, 0, 0));
	CHECK(sethostname("z", 1) == -1 && errno == EPERM);
	CHECK(unshare(CLONE_NEWUSER) == 0);
	CHECK(is(FULL, FULL, 0) && status("CapBnd") == FULL);
	CHECK(unshare(CLONE_NEWUTS) == 0 && sethostname("z", 1) == 0);
}

static void exec_child(void)
{
	/* Root in our namespace: execve gives the bounding set (and the
	 * inheritable bits), whatever the effective set was. */
	CHECK(prctl(PR_CAPBSET_DROP, CAP_CHOWN, 0, 0, 0) == 0);
	CHECK(set(0, BIT(CAP_KILL), BIT(CAP_KILL)) == 0);
	CHECK(reexec("root") == 0);
	/* Not root (uid 0 not mapped): nothing survives but the ambient
	 * set. */
	CHECK(unshare(CLONE_NEWUSER) == 0 && is(FULL, FULL, 0));
	CHECK(reexec("nobody") == 0);
	CHECK(set(FULL, FULL, BIT(CAP_KILL)) == 0 && ambient(PR_CAP_AMBIENT_RAISE, CAP_KILL) == 0);
	CHECK(reexec("ambient") == 0);
}

static int after_exec(const char *how)
{
	int ok;
	if (strcmp(how, "root") == 0)
		ok = is(FULL & ~BIT(CAP_CHOWN), FULL & ~BIT(CAP_CHOWN), BIT(CAP_KILL)) &&
		     status("CapBnd") == (FULL & ~BIT(CAP_CHOWN));
	else if (strcmp(how, "nobody") == 0)
		ok = is(0, 0, 0) && status("CapBnd") == FULL;
	else
		ok = is(BIT(CAP_KILL), BIT(CAP_KILL), BIT(CAP_KILL)) &&
		     status("CapAmb") == BIT(CAP_KILL);
	printf("%s   after execve (%s)\n", ok ? "ok" : "FAIL", how);
	return ok ? 0 : 1;
}

static int in_child(void (*fn)(void))
{
	fflush(stdout);
	pid_t pid = fork();
	if (pid == 0) {
		if (become_root() != 0) {
			printf("FAIL become_root\n");
			_exit(1);
		}
		fn();
		fflush(stdout);
		_exit(failures ? 1 : 0);
	}
	int st = 0;
	waitpid(pid, &st, 0);
	return WIFEXITED(st) && WEXITSTATUS(st) == 0;
}

int main(int argc, char **argv)
{
	setvbuf(stdout, NULL, _IOLBF, 0);
	if (argc > 1)
		return after_exec(argv[1]);
	if (!mkdtemp(tmp))
		return 2;
	printf("# capget and capset versions\n");
	CHECK(in_child(versions));
	printf("# the sets and capset's rules\n");
	CHECK(in_child(sets));
	printf("# ambient and bounding sets\n");
	CHECK(in_child(ambient_and_bounding));
	printf("# without CAP_SYS_ADMIN\n");
	CHECK(in_child(dropped));
	printf("# execve\n");
	CHECK(in_child(exec_child));
	rmdir(tmp);
	printf("%s\n", failures ? "FAILED" : "PASSED");
	return failures ? 1 : 0;
}
