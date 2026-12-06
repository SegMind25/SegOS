/*
 * Phase 8 conformance test: UTS and IPC namespaces, and System V shared
 * memory (what X's MIT-SHM, ALSA's dmix and container tools use).
 *
 * UTS: a new namespace starts with its parent's names; sethostname and
 * setdomainname change only it (uname, /proc/sys/kernel/hostname), need
 * privilege over the namespace's owner, and reject names over 64 bytes.
 * IPC: a new namespace has no segments; inside one, shmget with keys and
 * IPC_PRIVATE, IPC_CREAT/IPC_EXCL, shmat (anywhere, at an address,
 * SHM_RND, read-only), sharing across fork, shmdt, the attach count,
 * IPC_STAT/IPC_SET/IPC_INFO/SHM_INFO, IPC_RMID while attached, and the
 * segment staying visible only in its own namespace.
 *
 * Everything happens inside new user namespaces (mapping the caller to
 * root), so it prints the same on Linux as root or not, and on SegOS.
 * `cargo xtask test` runs it on both; both must print exactly
 * sysvipc.expected and exit with 0. It never prints an id that depends
 * on the machine.
 */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <sched.h>
#include <setjmp.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ipc.h>
#include <sys/mman.h>
#include <sys/shm.h>
#include <sys/syscall.h>
#include <sys/utsname.h>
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

static char buf[512];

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

static void ns_link(const char *name, char *out, size_t size)
{
	char path[64];
	snprintf(path, sizeof path, "/proc/self/ns/%s", name);
	ssize_t n = readlink(path, out, size - 1);
	out[n > 0 ? n : 0] = 0;
}

static uid_t outer_uid;
static gid_t outer_gid;

/* Enters a new user namespace (plus `more`) as its root. */
static int become_root(int more)
{
	if (unshare(CLONE_NEWUSER | more) != 0)
		return -1;
	char line[64];
	snprintf(line, sizeof line, "0 %u 1", (unsigned)outer_uid);
	if (write_file("/proc/self/uid_map", line) != 0)
		return -1;
	if (write_file("/proc/self/setgroups", "deny") != 0)
		return -1;
	snprintf(line, sizeof line, "0 %u 1", (unsigned)outer_gid);
	return write_file("/proc/self/gid_map", line);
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
	int status;
	if (waitpid(pid, &status, 0) != pid)
		return -1;
	return status;
}

static int child_ok(int status)
{
	return WIFEXITED(status) && WEXITSTATUS(status) == 0;
}

static char outer_host[65];

static void uts_child(void)
{
	char before[64], after[64];
	struct utsname u;
	ns_link("uts", before, sizeof before);
	CHECK(strncmp(before, "uts:[", 5) == 0);
	CHECK(unshare(CLONE_NEWUSER) == 0);
	/* The UTS namespace still belongs to the initial user namespace. */
	CHECK(sethostname("x", 1) == -1 && errno == EPERM);
	CHECK(unshare(CLONE_NEWUTS) == 0);
	ns_link("uts", after, sizeof after);
	CHECK(strncmp(after, "uts:[", 5) == 0 && strcmp(before, after) != 0);
	CHECK(uname(&u) == 0 && strcmp(u.nodename, outer_host) == 0);
	CHECK(sethostname("segos-uts", 9) == 0);
	CHECK(uname(&u) == 0 && strcmp(u.nodename, "segos-uts") == 0);
	CHECK(gethostname(buf, sizeof buf) == 0 && strcmp(buf, "segos-uts") == 0);
	CHECK(read_file("/proc/sys/kernel/hostname") > 0 &&
	      strcmp(buf, "segos-uts\n") == 0);
	CHECK(setdomainname("example.org", 11) == 0);
	CHECK(uname(&u) == 0 && strcmp(u.domainname, "example.org") == 0);
	CHECK(read_file("/proc/sys/kernel/domainname") > 0 &&
	      strcmp(buf, "example.org\n") == 0);
	/* Exactly 64 bytes is the most. */
	char long_name[66];
	memset(long_name, 'h', sizeof long_name);
	CHECK(sethostname(long_name, 65) == -1 && errno == EINVAL);
	CHECK(sethostname(long_name, 64) == 0);
	CHECK(uname(&u) == 0 && strlen(u.nodename) == 64);
	CHECK(sethostname("short", 5) == 0);
	CHECK(uname(&u) == 0 && strcmp(u.nodename, "short") == 0);
	CHECK(read_file("/proc/sys/kernel/ostype") > 0 &&
	      strcmp(buf, "Linux\n") == 0);
	CHECK(uname(&u) == 0 && read_file("/proc/sys/kernel/osrelease") > 0 &&
	      strncmp(buf, u.release, strlen(u.release)) == 0);
}

static void uts(void)
{
	struct utsname u;
	CHECK(uname(&u) == 0 && strlen(u.nodename) > 0);
	strcpy(outer_host, u.nodename);
	CHECK(child_ok(in_child(uts_child)));
	/* The parent's names did not change. */
	CHECK(uname(&u) == 0 && strcmp(u.nodename, outer_host) == 0);
}

static int in_child_ns(void);

static sigjmp_buf jump;

static void on_segv(int sig)
{
	(void)sig;
	siglongjmp(jump, 1);
}

static unsigned long nattch(int id)
{
	struct shmid_ds ds;
	return shmctl(id, IPC_STAT, &ds) == 0 ? ds.shm_nattch : 999;
}

static void shm_child(void)
{
	char before[64], after[64];
	ns_link("ipc", before, sizeof before);
	CHECK(become_root(CLONE_NEWIPC) == 0);
	ns_link("ipc", after, sizeof after);
	CHECK(strncmp(after, "ipc:[", 5) == 0 && strcmp(before, after) != 0);
	CHECK(syscall(SYS_clone, CLONE_NEWIPC | CLONE_SYSVSEM | SIGCHLD, 0, 0,
		      0, 0) == -1 &&
	      errno == EINVAL);

	/* A new namespace has no segments; ids start at 0. */
	struct shm_info info;
	CHECK(shmctl(0, SHM_INFO, (struct shmid_ds *)&info) == 0 &&
	      info.used_ids == 0);
	CHECK(shmget(0x5e605, 4096, 0600) == -1 && errno == ENOENT);
	CHECK(shmget(IPC_PRIVATE, 0, IPC_CREAT | 0600) == -1 &&
	      errno == EINVAL);
	int id = shmget(0x5e605, 10000, IPC_CREAT | 0600);
	CHECK(id == 0);
	CHECK(shmget(0x5e605, 4096, 0600) == id);
	CHECK(shmget(0x5e605, 20000, 0600) == -1 && errno == EINVAL);
	CHECK(shmget(0x5e605, 4096, IPC_CREAT | IPC_EXCL | 0600) == -1 &&
	      errno == EEXIST);
	int priv = shmget(IPC_PRIVATE, 4096, IPC_CREAT | 0640);
	CHECK(priv == 1);
	CHECK(shmget(IPC_PRIVATE, 4096, 0600) != priv);

	struct shmid_ds ds;
	CHECK(shmctl(id, IPC_STAT, &ds) == 0 && ds.shm_segsz == 10000 &&
	      ds.shm_perm.__key == 0x5e605 && (ds.shm_perm.mode & 0777) == 0600 &&
	      ds.shm_perm.uid == 0 && ds.shm_perm.cuid == 0 &&
	      ds.shm_nattch == 0 && ds.shm_cpid == getpid() &&
	      ds.shm_lpid == 0 && ds.shm_atime == 0 && ds.shm_ctime > 0);
	CHECK(shmctl(12345, IPC_STAT, &ds) == -1 && errno == EINVAL);
	CHECK(shmctl(id, 999, &ds) == -1 && errno == EINVAL);

	/* Attach anywhere: zeroed memory, rounded up to pages. */
	char *p = shmat(id, NULL, 0);
	CHECK(p != (void *)-1 && ((uintptr_t)p & 4095) == 0);
	CHECK(p[0] == 0 && p[9999] == 0 && p[12287] == 0);
	strcpy(p, "hello");
	CHECK(nattch(id) == 1);
	CHECK(shmctl(id, IPC_STAT, &ds) == 0 && ds.shm_lpid == getpid() &&
	      ds.shm_atime > 0);

	/* A second attach sees the same memory. */
	char *q = shmat(id, NULL, 0);
	CHECK(q != (void *)-1 && q != p && strcmp(q, "hello") == 0);
	q[0] = 'j';
	CHECK(strcmp(p, "jello") == 0 && nattch(id) == 2);

	/* /proc/self/maps names it as Linux does. */
	FILE *maps = fopen("/proc/self/maps", "r");
	int named = 0;
	while (maps && fgets(buf, sizeof buf, maps))
		if (strstr(buf, "/SYSV0005e605 (deleted)"))
			named++;
	if (maps)
		fclose(maps);
	CHECK(named == 2);
	CHECK(shmdt(q) == 0 && nattch(id) == 1);
	CHECK(shmdt(q) == -1 && errno == EINVAL);
	CHECK(shmdt(p + 4096) == -1 && errno == EINVAL);

	/* A fork shares the attachment (and adds to the count); its writes
	 * show in the parent; its exit takes its attach away. */
	int ready[2], go[2];
	CHECK(pipe(ready) == 0 && pipe(go) == 0);
	fflush(stdout);
	pid_t pid = fork();
	if (pid == 0) {
		char c;
		strcpy(p, "from the child");
		write(ready[1], "r", 1);
		read(go[0], &c, 1);
		_exit(0);
	}
	char c;
	CHECK(read(ready[0], &c, 1) == 1 && strcmp(p, "from the child") == 0);
	CHECK(nattch(id) == 2);
	CHECK(write(go[1], "g", 1) == 1);
	int status;
	CHECK(waitpid(pid, &status, 0) == pid && WIFEXITED(status));
	CHECK(nattch(id) == 1);
	CHECK(shmdt(p) == 0 && nattch(id) == 0);
	CHECK(shmctl(id, IPC_STAT, &ds) == 0 && ds.shm_dtime > 0);

	/* At a given address: aligned, rounded with SHM_RND, never over
	 * another mapping unless SHM_REMAP. */
	char *area = mmap(NULL, 8 * 4096, PROT_NONE,
			  MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
	CHECK(area != MAP_FAILED && munmap(area, 8 * 4096) == 0);
	CHECK(shmat(id, area + 1, 0) == (void *)-1 && errno == EINVAL);
	CHECK(shmat(id, area + 1, SHM_RND) == area);
	CHECK(strcmp(area, "from the child") == 0);
	CHECK(shmat(id, area, 0) == (void *)-1 && errno == EINVAL);
	CHECK(shmat(id, area, SHM_REMAP) == area && nattch(id) == 1);
	CHECK(shmat(id, NULL, SHM_REMAP) == (void *)-1 && errno == EINVAL);
	CHECK(shmdt(area) == 0);

	/* Read-only: a write is SIGSEGV. */
	char *ro = shmat(id, NULL, SHM_RDONLY);
	CHECK(ro != (void *)-1 && strcmp(ro, "from the child") == 0);
	signal(SIGSEGV, on_segv);
	int faulted = 0;
	if (sigsetjmp(jump, 1) == 0)
		*(volatile char *)ro = 'x';
	else
		faulted = 1;
	signal(SIGSEGV, SIG_DFL);
	CHECK(faulted == 1);
	CHECK(shmdt(ro) == 0);

	/* IPC_SET changes the mode (and keeps the owner); IPC_INFO and
	 * SHM_INFO count what there is. */
	CHECK(shmctl(id, IPC_STAT, &ds) == 0);
	ds.shm_perm.mode = 0644;
	CHECK(shmctl(id, IPC_SET, &ds) == 0);
	CHECK(shmctl(id, IPC_STAT, &ds) == 0 &&
	      (ds.shm_perm.mode & 0777) == 0644);
	ds.shm_perm.uid = 12345; /* not mapped here */
	CHECK(shmctl(id, IPC_SET, &ds) == -1 && errno == EINVAL);
	struct shminfo limits;
	CHECK(shmctl(0, IPC_INFO, (struct shmid_ds *)&limits) >= 1 &&
	      limits.shmmni == 4096 && limits.shmmin == 1 &&
	      limits.shmmax >= 0x7fffffff);
	CHECK(shmctl(0, SHM_INFO, (struct shmid_ds *)&info) >= 1 &&
	      info.used_ids == 3 && info.shm_tot >= 5);
	CHECK(shmctl(1, SHM_STAT, &ds) == priv &&
	      (ds.shm_perm.mode & 0777) == 0640);

	/* IPC_RMID while attached: the key is free at once, the memory
	 * stays until the last detach, then the id is gone. */
	p = shmat(id, NULL, 0);
	CHECK(p != (void *)-1);
	CHECK(shmctl(id, IPC_RMID, NULL) == 0);
	CHECK(shmget(0x5e605, 4096, 0600) == -1 && errno == ENOENT);
	CHECK(shmctl(id, IPC_STAT, &ds) == 0 && ds.shm_perm.__key == 0 &&
	      (ds.shm_perm.mode & SHM_DEST) && ds.shm_nattch == 1);
	CHECK(strcmp(p, "from the child") == 0);
	CHECK(shmdt(p) == 0);
	CHECK(shmctl(id, IPC_STAT, &ds) == -1 && errno == EINVAL);
	int fresh = shmget(0x5e605, 4096, IPC_CREAT | IPC_EXCL | 0600);
	/* Indexes are handed out cyclically: the next after the last. */
	CHECK(fresh == 3);
	/* Removed and unattached: gone at once. */
	CHECK(shmctl(fresh, IPC_RMID, NULL) == 0);
	CHECK(shmctl(fresh, IPC_STAT, &ds) == -1 && errno == EINVAL);

	/* A segment of a namespace is invisible outside it. */
	char line[64];
	snprintf(line, sizeof line, "%10d %10d  %4o %21d", 0, priv, 0640, 4096);
	CHECK(read_file("/proc/sysvipc/shm") > 0 &&
	      strncmp(buf, "       key      shmid perms", 27) == 0 &&
	      strstr(buf, line) != NULL);
	CHECK(child_ok(in_child_ns()));
}

/* In yet another IPC namespace: none of the parent's segments. */
static void other_ns(void)
{
	struct shmid_ds ds;
	struct shm_info info;
	CHECK(unshare(CLONE_NEWIPC) == 0);
	CHECK(shmctl(1, IPC_STAT, &ds) == -1 && errno == EINVAL);
	CHECK(shmctl(0, SHM_INFO, (struct shmid_ds *)&info) == 0 &&
	      info.used_ids == 0);
	CHECK(shmget(IPC_PRIVATE, 4096, IPC_CREAT | 0600) == 0);
}

static int in_child_ns(void)
{
	return in_child(other_ns);
}

int main(void)
{
	setvbuf(stdout, NULL, _IONBF, 0);
	outer_uid = getuid();
	outer_gid = getgid();
	section("uts namespace");
	uts();
	section("ipc namespace and shared memory");
	CHECK(child_ok(in_child(shm_child)));
	if (failures) {
		printf("FAILED (%d)\n", failures);
		return 1;
	}
	printf("PASSED\n");
	return 0;
}
