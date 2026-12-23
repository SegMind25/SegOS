/*
 * Conformance test: record locks (fcntl F_SETLK and F_OFD_SETLK), and
 * readlinkat of an open link. `cargo xtask test` runs it on Linux and on
 * SegOS; both must print exactly locks.expected and exit with 0.
 */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static int failures;

static void check(int good, const char *what, int line)
{
	int e = errno;
	if (good) {
		printf("ok   %s\n", what);
	} else {
		printf("FAIL %s (line %d, errno %d)\n", what, line, e);
		failures++;
	}
}
#define CHECK(cond) (errno = 0, check((cond), #cond, __LINE__))
#define FAILS(call, e) \
	(errno = 0, check((call) == -1 && errno == (e), #call " fails: " #e, __LINE__))

static char dir[] = "/tmp/segos-locks-XXXXXX";

static int lk(int fd, int cmd, int type, off_t start, off_t len)
{
	struct flock l = { .l_type = type, .l_whence = SEEK_SET,
			   .l_start = start, .l_len = len };
	return fcntl(fd, cmd, &l);
}

/* What another process sees in the way of a write lock on a byte: "-" for
 * nothing, else type, start, length, and whether `pid` has it. */
static const char *seen(off_t at, pid_t pid)
{
	static char text[64];
	int p[2];
	memset(text, 0, sizeof text);
	if (pipe(p) != 0)
		return "pipe";
	fflush(stdout);
	pid_t kid = fork();
	if (kid == 0) {
		int fd = open("f", O_RDWR);
		struct flock l = { .l_type = F_WRLCK, .l_start = at, .l_len = 1 };
		char out[64] = "-";
		if (fcntl(fd, F_GETLK, &l) != 0)
			strcpy(out, "error");
		else if (l.l_type != F_UNLCK)
			snprintf(out, sizeof out, "%c %ld %ld %d",
				 l.l_type == F_WRLCK ? 'w' : 'r', (long)l.l_start,
				 (long)l.l_len, l.l_pid == pid);
		if (write(p[1], out, strlen(out)) < 0)
			_exit(1);
		_exit(0);
	}
	close(p[1]);
	if (read(p[0], text, sizeof text - 1) < 0)
		text[0] = 0;
	close(p[0]);
	waitpid(kid, NULL, 0);
	return text;
}
#define SEEN(at, what) \
	check(strcmp(seen(at, getpid()), what) == 0, "byte " #at ": " what, __LINE__)

static void ranges(void)
{
	int fd = open("f", O_RDWR | O_CREAT, 0600), ro = open("f", O_RDONLY);
	SEEN(0, "-");
	CHECK(lk(fd, F_SETLK, F_WRLCK, 10, 20) == 0);
	SEEN(9, "-");
	SEEN(10, "w 10 20 1");
	SEEN(29, "w 10 20 1");
	SEEN(30, "-");
	/* Part of it becomes a read lock, part goes. */
	CHECK(lk(fd, F_SETLK, F_RDLCK, 15, 5) == 0);
	SEEN(12, "w 10 5 1");
	SEEN(15, "r 15 5 1");
	SEEN(20, "w 20 10 1");
	CHECK(lk(fd, F_SETLK, F_UNLCK, 22, 2) == 0);
	SEEN(21, "w 20 2 1");
	SEEN(22, "-");
	SEEN(24, "w 24 6 1");
	/* A length of 0 reaches to the end, a negative one back. */
	CHECK(lk(fd, F_SETLK, F_WRLCK, 100, 0) == 0);
	SEEN(1000000, "w 100 0 1");
	CHECK(lk(fd, F_SETLK, F_WRLCK, 60, -10) == 0);
	SEEN(50, "w 50 10 1");
	FAILS(lk(fd, F_SETLK, F_WRLCK, 5, -10), EINVAL);
	FAILS(lk(fd, F_SETLK, 9, 0, 1), EINVAL);
	FAILS(lk(ro, F_SETLK, F_WRLCK, 0, 1), EBADF);
	FAILS(lk(77, F_SETLK, F_WRLCK, 0, 1), EBADF);
	/* Closing any descriptor of the file drops them all. */
	close(ro);
	SEEN(1000000, "-");
	SEEN(10, "-");
	close(fd);
}

static int status_of(pid_t kid)
{
	int st = -1;
	waitpid(kid, &st, 0);
	return WIFEXITED(st) ? WEXITSTATUS(st) : -1;
}

static void contention(void)
{
	int fd = open("f", O_RDWR), go[2], done[2];
	char c = 0;
	struct timespec nap = { 0, 100000000 };
	CHECK(pipe(go) == 0 && pipe(done) == 0);
	CHECK(lk(fd, F_SETLK, F_WRLCK, 0, 10) == 0);
	fflush(stdout);
	pid_t kid = fork();
	if (kid == 0) {
		/* Not inherited; refused, then waited for. */
		if (lk(fd, F_SETLK, F_RDLCK, 5, 1) != -1 || errno != EAGAIN)
			_exit(1);
		if (lk(fd, F_SETLK, F_RDLCK, 10, 1) != 0)
			_exit(2);
		if (write(go[1], &c, 1) != 1)
			_exit(3);
		if (lk(fd, F_SETLKW, F_WRLCK, 0, 10) != 0)
			_exit(4);
		if (write(done[1], &c, 1) != 1)
			_exit(5);
		_exit(0);
	}
	CHECK(read(go[0], &c, 1) == 1);
	nanosleep(&nap, NULL);
	CHECK(fcntl(done[0], F_SETFL, O_NONBLOCK) == 0);
	FAILS(read(done[0], &c, 1), EAGAIN);
	CHECK(lk(fd, F_SETLK, F_UNLCK, 0, 0) == 0);
	CHECK(status_of(kid) == 0);
	/* What it held went with it. */
	CHECK(lk(fd, F_SETLK, F_WRLCK, 0, 0) == 0);
	CHECK(lk(fd, F_SETLK, F_UNLCK, 0, 0) == 0);

	/* Two that would wait for each other for ever. */
	CHECK(lk(fd, F_SETLK, F_WRLCK, 0, 1) == 0);
	fflush(stdout);
	kid = fork();
	if (kid == 0) {
		if (lk(fd, F_SETLK, F_WRLCK, 1, 1) != 0 || write(go[1], &c, 1) != 1)
			_exit(1);
		_exit(lk(fd, F_SETLKW, F_WRLCK, 0, 1) == 0 ? 0 : 2);
	}
	CHECK(read(go[0], &c, 1) == 1);
	nanosleep(&nap, NULL);
	nanosleep(&nap, NULL);
	FAILS(lk(fd, F_SETLKW, F_WRLCK, 1, 1), EDEADLK);
	CHECK(lk(fd, F_SETLK, F_UNLCK, 0, 0) == 0);
	CHECK(status_of(kid) == 0);
	close(fd);
}

static void open_files(void)
{
	int a = open("f", O_RDWR), b = open("f", O_RDWR), c = dup(a);
	CHECK(lk(a, F_OFD_SETLKW, F_WRLCK, 0, 0) == 0);
	FAILS(lk(b, F_OFD_SETLK, F_RDLCK, 3, 1), EAGAIN);
	FAILS(lk(b, F_SETLK, F_RDLCK, 3, 1), EAGAIN);
	SEEN(3, "w 0 0 0");
	struct flock l = { .l_type = F_WRLCK, .l_len = 1 };
	CHECK(fcntl(b, F_OFD_GETLK, &l) == 0 && l.l_type == F_WRLCK && l.l_pid == -1);
	l = (struct flock){ .l_type = F_WRLCK, .l_len = 1, .l_pid = 1 };
	FAILS(fcntl(b, F_OFD_SETLK, &l), EINVAL);
	/* It goes with the last descriptor of that open file, no sooner. */
	close(a);
	FAILS(lk(b, F_OFD_SETLK, F_RDLCK, 3, 1), EAGAIN);
	close(c);
	CHECK(lk(b, F_OFD_SETLK, F_RDLCK, 3, 1) == 0);
	close(b);
}

static void links(void)
{
	char to[16] = "";
	CHECK(symlink("nowhere", "l") == 0);
	int fd = open("l", O_PATH | O_NOFOLLOW);
	CHECK(readlinkat(fd, "", to, sizeof to) == 7 && strcmp(to, "nowhere") == 0);
	FAILS(readlinkat(AT_FDCWD, "", to, sizeof to), ENOENT);
	close(fd);
}

int main(void)
{
	alarm(60);
	if (!mkdtemp(dir) || chdir(dir) != 0) {
		perror(dir);
		return 1;
	}
	ranges();
	contention();
	open_files();
	links();
	unlink("f");
	unlink("l");
	rmdir(dir);
	printf(failures ? "FAILED\n" : "PASSED\n");
	return failures != 0;
}
