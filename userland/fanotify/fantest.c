/*
 * fanotify permission events, as an on-access scanner uses them: a
 * FAN_CLASS_CONTENT group marks a file for FAN_OPEN_PERM,
 * FAN_ACCESS_PERM and FAN_OPEN_EXEC_PERM; a child opening, reading or
 * executing it waits until the group answers, and fails with EPERM on
 * FAN_DENY. Each event gives the listener a descriptor for the file
 * (whose use reports nothing). Responses to unknown descriptors fail;
 * requests still waiting when the group is closed are allowed.
 *
 * It needs CAP_SYS_ADMIN, so it is not one of the conformance tests
 * (those must print the same as any user on Linux): the shell session
 * of `cargo xtask test` runs it on SegOS, and it was checked as root on
 * Linux. Prints FANTEST-PASSED last when everything held.
 */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/fanotify.h>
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

static char dir[] = "/tmp/fantestXXXXXX";
static char file[64], prog[64];
static struct fanotify_event_metadata ev;
/* The group (children close their copy: it would keep it alive). */
static int g = -1;

/* The next event (blocking). */
static int next(int grp)
{
	return read(grp, &ev, sizeof ev) == sizeof ev;
}

static int respond(int grp, int fd, unsigned answer)
{
	struct fanotify_response r = {fd, answer};
	return write(grp, &r, sizeof r) == sizeof r ? 0 : -1;
}

static int same_file(int fd)
{
	struct stat a, b;
	return fstat(fd, &a) == 0 && stat(file, &b) == 0 && a.st_ino == b.st_ino &&
	       a.st_dev == b.st_dev;
}

static int link_is_file(int fd)
{
	char path[64], l[128];
	snprintf(path, sizeof path, "/proc/self/fd/%d", fd);
	ssize_t n = readlink(path, l, sizeof l - 1);
	l[n > 0 ? n : 0] = 0;
	return strcmp(l, file) == 0;
}

/* A child that opens and reads the file: exit 0, or 1 when the open
 * fails with EPERM, 2 when the read does. */
static pid_t opener(void)
{
	fflush(stdout);
	pid_t pid = fork();
	if (pid == 0) {
		char b[8];
		close(g);
		int fd = open(file, O_RDONLY);
		if (fd < 0)
			_exit(errno == EPERM ? 1 : 10);
		ssize_t n = read(fd, b, sizeof b);
		int e = errno;
		close(fd);
		if (n < 0)
			_exit(e == EPERM ? 2 : 11);
		_exit(n == 6 ? 0 : 12);
	}
	return pid;
}

static int exit_code(pid_t pid)
{
	int st = 0;
	if (waitpid(pid, &st, 0) != pid || !WIFEXITED(st))
		return -1;
	return WEXITSTATUS(st);
}

static int copy_self(const char *to)
{
	int in = open("/proc/self/exe", O_RDONLY);
	int out = open(to, O_WRONLY | O_CREAT | O_TRUNC, 0755);
	char b[4096];
	ssize_t n;
	if (in < 0 || out < 0)
		return -1;
	while ((n = read(in, b, sizeof b)) > 0)
		if (write(out, b, n) != n)
			return -1;
	close(in);
	close(out);
	return n == 0 ? 0 : -1;
}

int main(int argc, char **argv __attribute__((unused)))
{
	setvbuf(stdout, NULL, _IOLBF, 0);
	if (argc > 1)
		return 0; /* run as the executed copy */
	if (!mkdtemp(dir))
		return 2;
	snprintf(file, sizeof file, "%s/f", dir);
	snprintf(prog, sizeof prog, "%s/prog", dir);
	int fd = open(file, O_WRONLY | O_CREAT, 0644);
	CHECK(fd >= 0 && write(fd, "secret", 6) == 6 && close(fd) == 0);
	CHECK(copy_self(prog) == 0);

	/* Permission marks need a CONTENT or PRE_CONTENT group. */
	int n = fanotify_init(FAN_CLASS_NOTIF, O_RDONLY);
	CHECK(n >= 0 && fanotify_mark(n, FAN_MARK_ADD, FAN_OPEN_PERM, AT_FDCWD, file) == -1 &&
	      errno == EINVAL);
	close(n);

	g = fanotify_init(FAN_CLASS_CONTENT | FAN_CLOEXEC, O_RDONLY | O_CLOEXEC);
	CHECK(g >= 0);
	CHECK(fanotify_mark(g, FAN_MARK_ADD,
			    FAN_OPEN_PERM | FAN_ACCESS_PERM | FAN_OPEN | FAN_CLOSE_NOWRITE,
			    AT_FDCWD, file) == 0);

	/* Open allowed, read denied. */
	pid_t pid = opener();
	CHECK(next(g) && ev.mask == FAN_OPEN_PERM && ev.pid == pid && ev.fd >= 0);
	CHECK(same_file(ev.fd) && link_is_file(ev.fd));
	CHECK(fcntl(ev.fd, F_GETFD) == FD_CLOEXEC);
	/* The listener's own descriptor reports nothing (no deadlock). */
	char b[8] = "";
	CHECK(read(ev.fd, b, sizeof b) == 6 && memcmp(b, "secret", 6) == 0);
	int open_fd = ev.fd;
	CHECK(respond(g, open_fd, FAN_ALLOW) == 0);
	CHECK(respond(g, open_fd, FAN_ALLOW) == -1 && errno == ENOENT);
	close(open_fd);
	CHECK(next(g) && ev.mask == FAN_OPEN && ev.pid == pid);
	close(ev.fd);
	CHECK(next(g) && ev.mask == FAN_ACCESS_PERM && ev.pid == pid);
	/* Bad responses. */
	struct fanotify_response bad = {ev.fd, 7};
	CHECK(write(g, &bad, sizeof bad) == -1 && errno == EINVAL);
	CHECK(write(g, &bad, 4) == -1 && errno == EINVAL);
	CHECK(respond(g, -1, FAN_ALLOW) == -1 && errno == EINVAL);
	CHECK(respond(g, ev.fd, FAN_DENY) == 0);
	close(ev.fd);
	CHECK(next(g) && ev.mask == FAN_CLOSE_NOWRITE && ev.pid == pid);
	close(ev.fd);
	CHECK(exit_code(pid) == 2);

	/* Open denied. */
	pid = opener();
	CHECK(next(g) && ev.mask == FAN_OPEN_PERM && ev.pid == pid);
	CHECK(respond(g, ev.fd, FAN_DENY) == 0);
	close(ev.fd);
	CHECK(exit_code(pid) == 1);

	/* Executing denied. */
	CHECK(fanotify_mark(g, FAN_MARK_ADD, FAN_OPEN_EXEC_PERM, AT_FDCWD, prog) == 0);
	fflush(stdout);
	pid = fork();
	if (pid == 0) {
		close(g);
		execl(prog, "prog", "x", (char *)NULL);
		_exit(errno == EPERM ? 3 : 13);
	}
	CHECK(next(g) && ev.mask == FAN_OPEN_EXEC_PERM && ev.pid == pid);
	CHECK(respond(g, ev.fd, FAN_DENY) == 0);
	close(ev.fd);
	CHECK(exit_code(pid) == 3);
	fflush(stdout);
	pid = fork();
	if (pid == 0) {
		close(g);
		execl(prog, "prog", "x", (char *)NULL);
		_exit(13);
	}
	CHECK(next(g) && ev.mask == FAN_OPEN_EXEC_PERM && ev.pid == pid);
	CHECK(respond(g, ev.fd, FAN_ALLOW) == 0);
	close(ev.fd);
	CHECK(exit_code(pid) == 0);

	/* Unanswered when the group is closed: allowed. */
	CHECK(fanotify_mark(g, FAN_MARK_REMOVE, FAN_ACCESS_PERM | FAN_OPEN | FAN_CLOSE_NOWRITE,
			    AT_FDCWD, file) == 0);
	pid = opener();
	CHECK(next(g) && ev.mask == FAN_OPEN_PERM && ev.pid == pid);
	close(ev.fd);
	CHECK(close(g) == 0);
	CHECK(exit_code(pid) == 0);

	unlink(file);
	unlink(prog);
	rmdir(dir);
	printf("FANTEST-%s\n", failures ? "FAILED" : "PASSED");
	return failures ? 1 : 0;
}
