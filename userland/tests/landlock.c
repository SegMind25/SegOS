/*
 * Conformance test: Landlock, the file-system rights of its ABI 3
 * (pacman sandboxes its downloads this way). The argument checks of the
 * three calls, then a sandboxed child: the whole tree readable, one
 * directory writable, and what that allows and denies (opening, creating,
 * removing, renaming, linking, truncating, listing), inherited by its own
 * children; and a second layer narrowing the first. `cargo xtask test`
 * runs it on Linux and on SegOS; both must print exactly
 * landlock.expected.
 */
#define _GNU_SOURCE
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/prctl.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

#ifndef SYS_landlock_create_ruleset
#define SYS_landlock_create_ruleset 444
#define SYS_landlock_add_rule 445
#define SYS_landlock_restrict_self 446
#endif

#define EXECUTE (1ULL << 0)
#define WRITE_FILE (1ULL << 1)
#define READ_FILE (1ULL << 2)
#define READ_DIR (1ULL << 3)
#define REMOVE_DIR (1ULL << 4)
#define REMOVE_FILE (1ULL << 5)
#define MAKE_DIR (1ULL << 7)
#define MAKE_REG (1ULL << 8)
#define MAKE_SYM (1ULL << 12)
#define REFER (1ULL << 13)
#define TRUNCATE (1ULL << 14)

#define READ (READ_FILE | READ_DIR | EXECUTE)
#define WRITE (WRITE_FILE | REMOVE_DIR | REMOVE_FILE | MAKE_DIR | MAKE_REG | MAKE_SYM | REFER | TRUNCATE)

struct ruleset_attr {
	uint64_t handled_access_fs;
};

struct path_beneath {
	uint64_t allowed_access;
	int32_t parent_fd;
} __attribute__((packed));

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

static long create(uint64_t handled)
{
	struct ruleset_attr a = {handled};
	return syscall(SYS_landlock_create_ruleset, &a, sizeof a, 0);
}

static long add(int ruleset, const char *path, uint64_t allowed)
{
	struct path_beneath b = {allowed, open(path, O_PATH | O_CLOEXEC)};
	long r = syscall(SYS_landlock_add_rule, ruleset, 1, &b, 0);
	int e = errno;
	close(b.parent_fd);
	errno = e;
	return r;
}

static long restrict_self(int ruleset)
{
	return syscall(SYS_landlock_restrict_self, ruleset, 0);
}

static char dir[] = "/tmp/landlockXXXXXX";
static char a[64], b[64], d[64];

static const char *in(const char *where, const char *name)
{
	static char p[4][128];
	static int n;
	char *s = p[n++ % 4];
	snprintf(s, 128, "%s/%s", where, name);
	return s;
}

static int touch(const char *p)
{
	int fd = open(p, O_WRONLY | O_CREAT | O_TRUNC, 0644);
	if (fd < 0)
		return -1;
	int ok = write(fd, "data", 4) == 4;
	close(fd);
	return ok ? 0 : -1;
}

static int opens(const char *p, int flags)
{
	int fd = open(p, flags);
	if (fd < 0)
		return 0;
	close(fd);
	return 1;
}

static void arguments(void)
{
	long abi = syscall(SYS_landlock_create_ruleset, NULL, 0, 1);
	CHECK(abi >= 3);
	CHECK(syscall(SYS_landlock_create_ruleset, NULL, 0, 1 << 30) == -1 && errno == EINVAL);
	CHECK(create(0) == -1 && errno == ENOMSG);
	CHECK(create(1ULL << 40) == -1 && errno == EINVAL);
	struct ruleset_attr small = {READ_FILE};
	CHECK(syscall(SYS_landlock_create_ruleset, &small, 4, 0) == -1 && errno == EINVAL);
	int r = create(READ_FILE | WRITE_FILE);
	CHECK(r >= 0 && (fcntl(r, F_GETFD) & FD_CLOEXEC));
	char link[64], target[64] = {0};
	snprintf(link, sizeof link, "/proc/self/fd/%d", r);
	CHECK(readlink(link, target, sizeof target - 1) > 0 &&
	      !strcmp(target, "anon_inode:[landlock-ruleset]"));
	CHECK(add(r, "/", READ_FILE) == 0);
	CHECK(add(r, "/", 0) == -1 && errno == ENOMSG);
	CHECK(add(r, "/", MAKE_REG) == -1 && errno == EINVAL);
	/* A file's rule allows only file rights. */
	CHECK(add(r, a, READ_FILE) == 0);
	CHECK(touch(in(a, "f")) == 0 && add(r, in(a, "f"), WRITE_FILE) == 0);
	unlink(in(a, "f"));
	struct path_beneath bad = {READ_FILE, -1};
	CHECK(syscall(SYS_landlock_add_rule, r, 1, &bad, 0) == -1 && errno == EBADF);
	CHECK(syscall(SYS_landlock_add_rule, 1, 1, &bad, 0) == -1 && errno == EBADFD);
	CHECK(syscall(SYS_landlock_add_rule, r, 1, &bad, 1) == -1 && errno == EINVAL);
	CHECK(syscall(SYS_landlock_add_rule, r, 99, &bad, 0) == -1 && errno == EINVAL);
	CHECK(syscall(SYS_landlock_restrict_self, 1, 0) == -1 && errno == EBADFD);
	CHECK(syscall(SYS_landlock_restrict_self, r, 1 << 30) == -1 && errno == EINVAL);
	close(r);
}

/* In a child: the tree readable, `a` writable. */
static int sandboxed(void)
{
	int r = create(READ | WRITE);
	if (r < 0 || add(r, "/", READ) != 0 || add(r, a, READ | WRITE) != 0)
		return 1;
	/* Kept open from before: still writable afterwards. */
	int early = open(in(b, "old"), O_WRONLY);
	CHECK(restrict_self(r) == 0);
	close(r);
	CHECK(early >= 0 && write(early, "x", 1) == 1);
	CHECK(opens("/proc/self/status", O_RDONLY));
	CHECK(opens(b, O_RDONLY | O_DIRECTORY));
	CHECK(opens(in(b, "old"), O_RDONLY));
	CHECK(!opens(in(b, "old"), O_WRONLY) && errno == EACCES);
	CHECK(!opens(in(b, "old"), O_RDWR) && errno == EACCES);
	CHECK(open(in(b, "new"), O_WRONLY | O_CREAT, 0644) == -1 && errno == EACCES);
	CHECK(mkdir(in(b, "sub"), 0755) == -1 && errno == EACCES);
	CHECK(symlink("x", in(b, "sym")) == -1 && errno == EACCES);
	CHECK(unlink(in(b, "old")) == -1 && errno == EACCES);
	CHECK(truncate(in(b, "old"), 0) == -1 && errno == EACCES);
	CHECK(rmdir(d) == -1 && errno == EACCES);
	/* The writable directory: anything. */
	CHECK(touch(in(a, "new")) == 0 && opens(in(a, "new"), O_RDWR));
	CHECK(truncate(in(a, "new"), 1) == 0);
	CHECK(mkdir(in(a, "sub"), 0755) == 0 && rmdir(in(a, "sub")) == 0);
	CHECK(symlink("new", in(a, "sym")) == 0 && unlink(in(a, "sym")) == 0);
	CHECK(rename(in(a, "new"), in(a, "renamed")) == 0);
	CHECK(link(in(a, "renamed"), in(a, "hard")) == 0 && unlink(in(a, "hard")) == 0);
	/* Out of it, or into it from elsewhere: not allowed. */
	CHECK(rename(in(a, "renamed"), in(b, "moved")) == -1 && errno == EACCES);
	CHECK(rename(in(b, "old"), in(a, "moved")) == -1 && errno == EACCES);
	CHECK(link(in(b, "old"), in(a, "hard")) == -1 && errno == EXDEV);
	CHECK(unlink(in(a, "renamed")) == 0);
	/* Its children are sandboxed too, even after exec. */
	fflush(stdout);
	pid_t pid = fork();
	if (pid == 0)
		_exit(open(in(b, "new"), O_WRONLY | O_CREAT, 0644) == -1 && errno == EACCES ? 0 : 1);
	int status = 0;
	CHECK(waitpid(pid, &status, 0) == pid && WIFEXITED(status) && WEXITSTATUS(status) == 0);
	fflush(stdout);
	pid = fork();
	if (pid == 0) {
		char cmd[128];
		snprintf(cmd, sizeof cmd, "echo x > %s", in(b, "fromsh"));
		close(2); /* the shell's complaint */
		execl("/bin/sh", "sh", "-c", cmd, (char *)NULL);
		_exit(99);
	}
	CHECK(waitpid(pid, &status, 0) == pid && WIFEXITED(status) && WEXITSTATUS(status) != 0);
	CHECK(access(in(b, "fromsh"), F_OK) == -1 && errno == ENOENT);
	/* A second layer: only `a/inner` writable now. */
	CHECK(mkdir(in(a, "inner"), 0755) == 0);
	r = create(WRITE_FILE | MAKE_REG | REMOVE_FILE);
	CHECK(r >= 0 && add(r, in(a, "inner"), WRITE_FILE | MAKE_REG | REMOVE_FILE) == 0 &&
	      restrict_self(r) == 0);
	CHECK(touch(in(a, "outer")) == -1 && errno == EACCES);
	CHECK(touch(in(in(a, "inner"), "f")) == 0 && unlink(in(in(a, "inner"), "f")) == 0);
	/* The first layer still holds where the second allows. */
	CHECK(rmdir(in(a, "inner")) == 0);
	return failures ? 1 : 0;
}

int main(void)
{
	setvbuf(stdout, NULL, _IOLBF, 0);
	/* restrict_self needs it (or CAP_SYS_ADMIN), before anything else. */
	prctl(PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0);
	if (!mkdtemp(dir)) {
		printf("mkdtemp: %d\n", errno);
		return 2;
	}
	snprintf(a, sizeof a, "%s/a", dir);
	snprintf(b, sizeof b, "%s/b", dir);
	snprintf(d, sizeof d, "%s/b/d", dir);
	if (mkdir(a, 0755) || mkdir(b, 0755) || mkdir(d, 0755) || touch(in(b, "old"))) {
		printf("setup: %d\n", errno);
		return 2;
	}
	printf("# arguments\n");
	arguments();
	printf("# a sandboxed child\n");
	fflush(stdout);
	pid_t pid = fork();
	if (pid == 0)
		_exit(sandboxed());
	int status = 0;
	CHECK(waitpid(pid, &status, 0) == pid && WIFEXITED(status) && WEXITSTATUS(status) == 0);
	/* The parent is not sandboxed. */
	CHECK(touch(in(b, "new")) == 0);
	unlink(in(b, "new"));
	unlink(in(b, "old"));
	rmdir(d);
	rmdir(a);
	rmdir(b);
	rmdir(dir);
	printf("%s\n", failures ? "FAILED" : "PASSED");
	return failures ? 1 : 0;
}
