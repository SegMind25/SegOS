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
 * segment staying visible only in its own namespace. Semaphores: values,
 * all-or-nothing semop, waiting (for more, for zero, with a timeout),
 * SEM_UNDO on exit, EINTR, EIDRM. Message queues: types, sizes, a full
 * queue, waiting senders and receivers, EIDRM.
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
#include <sys/msg.h>
#include <sys/sem.h>
#include <time.h>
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

/* Waits until process `pid` sleeps (state S in /proc/<pid>/stat). */
static void wait_asleep(pid_t pid)
{
	char path[64], st[256];
	snprintf(path, sizeof path, "/proc/%d/stat", (int)pid);
	for (int i = 0; i < 2000; i++) {
		int fd = open(path, O_RDONLY);
		ssize_t n = fd >= 0 ? read(fd, st, sizeof st - 1) : -1;
		if (fd >= 0)
			close(fd);
		if (n > 0) {
			st[n] = 0;
			char *e = strrchr(st, ')');
			if (e && e[1] == ' ' && e[2] == 'S')
				break;
		}
		usleep(5000);
	}
	usleep(20000);
}

union semun {
	int val;
	struct semid_ds *buf;
	unsigned short *array;
	struct seminfo *__buf;
};

static int sem_set;

/* Waits until semaphore `num` has `n` callers waiting to decrease
 * (GETNCNT) or for zero (GETZCNT). */
static int wait_count(int cmd, int num, int n)
{
	for (int i = 0; i < 4000; i++) {
		if (semctl(sem_set, num, cmd) == n)
			return 1;
		usleep(5000);
	}
	return 0;
}

static void on_usr1(int sig)
{
	(void)sig;
}

/* A child that does one semop and exits 0 if it ends with `want_errno`
 * (0: success). */
static pid_t sem_child_op(short num, short op, short flg, int want_errno)
{
	fflush(stdout);
	pid_t pid = fork();
	if (pid == 0) {
		struct sembuf b = {num, op, flg};
		int r = semop(sem_set, &b, 1);
		_exit(want_errno ? !(r == -1 && errno == want_errno) : r != 0);
	}
	return pid;
}

static int reaped_ok(pid_t pid)
{
	int status;
	return waitpid(pid, &status, 0) == pid && child_ok(status);
}

static void sem_child(void)
{
	CHECK(become_root(CLONE_NEWIPC) == 0);
	CHECK(semget(IPC_PRIVATE, 0, IPC_CREAT | 0600) == -1 && errno == EINVAL);
	CHECK(semget(0x5e60, 3, 0600) == -1 && errno == ENOENT);
	int id = semget(0x5e60, 3, IPC_CREAT | 0600);
	sem_set = id;
	CHECK(id == 0);
	CHECK(semget(0x5e60, 0, 0600) == id && semget(0x5e60, 3, 0600) == id);
	CHECK(semget(0x5e60, 4, 0600) == -1 && errno == EINVAL);
	CHECK(semget(0x5e60, 3, IPC_CREAT | IPC_EXCL | 0600) == -1 &&
	      errno == EEXIST);
	struct semid_ds ds;
	union semun arg = {.buf = &ds};
	CHECK(semctl(id, 0, IPC_STAT, arg) == 0 && ds.sem_nsems == 3 &&
	      (ds.sem_perm.mode & 0777) == 0600 && ds.sem_perm.uid == 0 &&
	      ds.sem_otime == 0 && ds.sem_ctime > 0);

	/* Values: SETVAL, GETVAL, SETALL, GETALL, GETPID. */
	CHECK(semctl(id, 0, GETVAL) == 0);
	CHECK(semctl(id, 0, SETVAL, (union semun){.val = 5}) == 0 &&
	      semctl(id, 0, GETVAL) == 5);
	CHECK(semctl(id, 0, SETVAL, (union semun){.val = 32768}) == -1 &&
	      errno == ERANGE);
	CHECK(semctl(id, 0, SETVAL, (union semun){.val = -1}) == -1 &&
	      errno == ERANGE);
	CHECK(semctl(id, 3, GETVAL) == -1 && errno == EINVAL);
	unsigned short all[3] = {1, 2, 3}, got[3] = {0};
	CHECK(semctl(id, 0, SETALL, (union semun){.array = all}) == 0);
	CHECK(semctl(id, 0, GETALL, (union semun){.array = got}) == 0 &&
	      got[0] == 1 && got[1] == 2 && got[2] == 3);
	CHECK(semctl(id, 1, GETPID) == getpid());
	CHECK(semctl(id, 0, 999) == -1 && errno == EINVAL);

	/* semop: all or nothing, IPC_NOWAIT, the limits. */
	struct sembuf dec0 = {0, -1, 0};
	CHECK(semop(id, &dec0, 1) == 0 && semctl(id, 0, GETVAL) == 0);
	struct sembuf nowait = {0, -1, IPC_NOWAIT};
	CHECK(semop(id, &nowait, 1) == -1 && errno == EAGAIN);
	struct sembuf two[2] = {{1, 1, 0}, {0, -1, IPC_NOWAIT}};
	CHECK(semop(id, two, 2) == -1 && errno == EAGAIN &&
	      semctl(id, 1, GETVAL) == 2);
	struct sembuf zero0 = {0, 0, 0};
	CHECK(semop(id, &zero0, 1) == 0);
	struct sembuf bad = {3, 1, 0};
	CHECK(semop(id, &bad, 1) == -1 && errno == EFBIG);
	CHECK(semop(id, two, 0) == -1 && errno == EINVAL);
	static struct sembuf many[501];
	CHECK(semop(id, many, 501) == -1 && errno == E2BIG);
	struct sembuf huge[2] = {{1, 32767, 0}};
	CHECK(semop(id, huge, 1) == -1 && errno == ERANGE);
	CHECK(semctl(id, 0, IPC_STAT, arg) == 0 && ds.sem_otime > 0);
	struct timespec ts = {0, 50 * 1000 * 1000};
	CHECK(semtimedop(id, &dec0, 1, &ts) == -1 && errno == EAGAIN);
	ts.tv_nsec = 1000000000;
	CHECK(semtimedop(id, &dec0, 1, &ts) == -1 && errno == EINVAL);

	/* A caller that has to wait sleeps (GETNCNT counts it) until
	 * another raises the value. */
	pid_t pid = sem_child_op(0, -1, 0, 0);
	CHECK(wait_count(GETNCNT, 0, 1));
	struct sembuf inc0 = {0, 1, 0};
	CHECK(semop(id, &inc0, 1) == 0);
	CHECK(reaped_ok(pid) && semctl(id, 0, GETVAL) == 0 &&
	      semctl(id, 0, GETNCNT) == 0);

	/* Waiting for zero (GETZCNT). */
	CHECK(semctl(id, 1, SETVAL, (union semun){.val = 1}) == 0);
	pid = sem_child_op(1, 0, 0, 0);
	CHECK(wait_count(GETZCNT, 1, 1));
	struct sembuf dec1 = {1, -1, 0};
	CHECK(semop(id, &dec1, 1) == 0 && reaped_ok(pid));

	/* SEM_UNDO: the child's -2 is given back when it exits. */
	pid = sem_child_op(2, -2, SEM_UNDO, 0);
	CHECK(reaped_ok(pid) && semctl(id, 2, GETVAL) == 3);

	/* A signal ends the wait with EINTR, even with SA_RESTART. */
	fflush(stdout);
	pid = fork();
	if (pid == 0) {
		struct sigaction sa = {.sa_handler = on_usr1,
				       .sa_flags = SA_RESTART};
		sigaction(SIGUSR1, &sa, NULL);
		int r = semop(id, &dec0, 1);
		_exit(!(r == -1 && errno == EINTR));
	}
	CHECK(wait_count(GETNCNT, 0, 1));
	CHECK(kill(pid, SIGUSR1) == 0 && reaped_ok(pid));

	/* IPC_INFO, SEM_INFO, SEM_STAT. */
	struct seminfo si;
	CHECK(semctl(0, 0, IPC_INFO, (union semun){.__buf = &si}) >= 0 &&
	      si.semmsl == 32000 && si.semvmx == 32767 && si.semopm == 500);
	CHECK(semctl(0, 0, SEM_INFO, (union semun){.__buf = &si}) == 0 &&
	      si.semusz == 1 && si.semaem == 3);
	CHECK(semctl(0, 0, SEM_STAT, arg) == id && ds.sem_nsems == 3);
	CHECK(read_file("/proc/sysvipc/sem") > 0 &&
	      strncmp(buf, "       key      semid perms      nsems", 37) == 0);

	/* IPC_SET; IPC_RMID wakes sleepers with EIDRM. */
	ds.sem_perm.mode = 0640;
	CHECK(semctl(id, 0, IPC_SET, arg) == 0);
	CHECK(semctl(id, 0, IPC_STAT, arg) == 0 &&
	      (ds.sem_perm.mode & 0777) == 0640);
	pid = sem_child_op(0, -1, 0, EIDRM);
	CHECK(wait_count(GETNCNT, 0, 1));
	CHECK(semctl(id, 0, IPC_RMID) == 0 && reaped_ok(pid));
	CHECK(semctl(id, 0, GETVAL) == -1 && errno == EINVAL);
	CHECK(semget(0x5e60, 1, 0600) == -1 && errno == ENOENT);
}

struct message {
	long mtype;
	char mtext[64];
};

static int queue;

static pid_t msg_child_rcv(long type, int want_errno)
{
	fflush(stdout);
	pid_t pid = fork();
	if (pid == 0) {
		struct message m;
		ssize_t n = msgrcv(queue, &m, sizeof m.mtext, type, 0);
		if (want_errno)
			_exit(!(n == -1 && errno == want_errno));
		_exit(!(n == 5 && m.mtype == type && memcmp(m.mtext, "later", 5) == 0));
	}
	return pid;
}

static void msg_child(void)
{
	CHECK(become_root(CLONE_NEWIPC) == 0);
	CHECK(msgget(0x5e61, 0600) == -1 && errno == ENOENT);
	int id = msgget(0x5e61, IPC_CREAT | 0600);
	queue = id;
	CHECK(id == 0);
	CHECK(msgget(0x5e61, 0) == id);
	CHECK(msgget(0x5e61, IPC_CREAT | IPC_EXCL) == -1 && errno == EEXIST);
	CHECK(msgget(IPC_PRIVATE, 0600) == 1);

	struct message m = {0, "x"};
	CHECK(msgsnd(id, &m, 1, 0) == -1 && errno == EINVAL);
	m.mtype = 1;
	CHECK(msgsnd(id, &m, 8193, 0) == -1 && errno == EINVAL);
	const char *texts[] = {"three", "one", "two"};
	long types[] = {3, 1, 2};
	for (int i = 0; i < 3; i++) {
		m.mtype = types[i];
		strcpy(m.mtext, texts[i]);
		CHECK(msgsnd(id, &m, strlen(texts[i]), 0) == 0);
	}
	struct msqid_ds ds;
	CHECK(msgctl(id, IPC_STAT, &ds) == 0 && ds.msg_qnum == 3 &&
	      ds.msg_cbytes == 11 && ds.msg_qbytes == 16384 &&
	      ds.msg_lspid == getpid() && ds.msg_lrpid == 0 &&
	      ds.msg_stime > 0 && ds.msg_rtime == 0);

	/* Which message msgrcv takes. */
	CHECK(msgrcv(id, &m, 64, 5, IPC_NOWAIT) == -1 && errno == ENOMSG);
	CHECK(msgrcv(id, &m, 64, -2, 0) == 3 && m.mtype == 1 &&
	      memcmp(m.mtext, "one", 3) == 0);
	CHECK(msgrcv(id, &m, 64, 2, MSG_EXCEPT) == 5 && m.mtype == 3);
	CHECK(msgrcv(id, &m, 2, 0, 0) == -1 && errno == E2BIG);
	CHECK(msgrcv(id, &m, 2, 0, MSG_NOERROR) == 2 && m.mtype == 2 &&
	      memcmp(m.mtext, "tw", 2) == 0);
	CHECK(msgctl(id, IPC_STAT, &ds) == 0 && ds.msg_qnum == 0 &&
	      ds.msg_cbytes == 0 && ds.msg_lrpid == getpid());

	/* A receiver waits for its type. */
	pid_t pid = msg_child_rcv(7, 0);
	wait_asleep(pid);
	m.mtype = 7;
	memcpy(m.mtext, "later", 5);
	CHECK(msgsnd(id, &m, 5, 0) == 0 && reaped_ok(pid));

	/* A full queue: a sender waits until there is room. */
	CHECK(msgctl(id, IPC_STAT, &ds) == 0);
	ds.msg_qbytes = 10;
	CHECK(msgctl(id, IPC_SET, &ds) == 0);
	CHECK(msgctl(id, IPC_STAT, &ds) == 0 && ds.msg_qbytes == 10);
	m.mtype = 1;
	CHECK(msgsnd(id, &m, 8, 0) == 0);
	CHECK(msgsnd(id, &m, 8, IPC_NOWAIT) == -1 && errno == EAGAIN);
	fflush(stdout);
	pid = fork();
	if (pid == 0)
		_exit(msgsnd(id, &m, 8, 0) != 0);
	wait_asleep(pid);
	CHECK(msgrcv(id, &m, 64, 0, 0) == 8 && reaped_ok(pid));
	CHECK(msgctl(id, IPC_STAT, &ds) == 0 && ds.msg_qnum == 1);
	/* More than the default needs CAP_SYS_RESOURCE outside. */
	ds.msg_qbytes = 20000;
	CHECK(msgctl(id, IPC_SET, &ds) == -1 && errno == EPERM);

	/* IPC_INFO, MSG_INFO, MSG_STAT, /proc/sysvipc/msg. */
	struct msginfo mi;
	CHECK(msgctl(0, IPC_INFO, (struct msqid_ds *)&mi) >= 0 &&
	      mi.msgmax == 8192 && mi.msgmnb == 16384);
	CHECK(msgctl(0, MSG_INFO, (struct msqid_ds *)&mi) == 1 &&
	      mi.msgpool == 2 && mi.msgmap == 1 && mi.msgtql == 8);
	CHECK(msgctl(1, MSG_STAT, &ds) == 1 && ds.msg_qnum == 0);
	CHECK(read_file("/proc/sysvipc/msg") > 0 &&
	      strncmp(buf, "       key      msqid perms      cbytes", 38) == 0);

	/* IPC_RMID wakes a waiting receiver with EIDRM. */
	pid = msg_child_rcv(9, EIDRM);
	wait_asleep(pid);
	CHECK(msgctl(id, IPC_RMID, NULL) == 0 && reaped_ok(pid));
	CHECK(msgsnd(id, &m, 1, 0) == -1 && errno == EINVAL);
	CHECK(msgget(0x5e61, 0) == -1 && errno == ENOENT);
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
	section("semaphores");
	CHECK(child_ok(in_child(sem_child)));
	section("message queues");
	CHECK(child_ok(in_child(msg_child)));
	if (failures) {
		printf("FAILED (%d)\n", failures);
		return 1;
	}
	printf("PASSED\n");
	return 0;
}
