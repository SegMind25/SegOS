/*
 * Conformance test: moving data inside the kernel (splice, tee,
 * copy_file_range, sendfile). `cargo xtask test` runs it on Linux and on
 * SegOS; both must print exactly splice.expected and exit with 0.
 */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/sendfile.h>
#include <sys/socket.h>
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
	} while (0)
#define FAILS(call, e) CHECK((call) == -1 && errno == e)

static char dir[] = "/tmp/segos-splice-XXXXXX";
static char buf[70000];

static ssize_t copy_range(int in, off_t *oi, int out, off_t *oo, size_t n, unsigned f)
{
	return syscall(SYS_copy_file_range, in, oi, out, oo, n, f);
}

/* Whether the file holds exactly `want`. */
static int holds(int fd, const char *want)
{
	ssize_t n = pread(fd, buf, sizeof buf, 0);
	return n == (ssize_t)strlen(want) && memcmp(buf, want, n) == 0;
}

static int next_is(int fd, const char *want)
{
	ssize_t n = read(fd, buf, sizeof buf);
	return n == (ssize_t)strlen(want) && memcmp(buf, want, n) == 0;
}

static int file(const char *name, const char *text)
{
	int fd = open(name, O_CREAT | O_TRUNC | O_RDWR, 0644);
	if (write(fd, text, strlen(text)) != (ssize_t)strlen(text) || lseek(fd, 0, SEEK_SET))
		return -1;
	return fd;
}

static void splices(void)
{
	int in = file("in", "hello, splice"), out = file("out", ""), p[2], q[2], sv[2];
	loff_t off = 7;

	printf("# splice\n");
	CHECK(pipe(p) == 0 && pipe(q) == 0 && in >= 0 && out >= 0);
	CHECK(splice(in, NULL, p[1], NULL, 5, 0) == 5 && lseek(in, 0, SEEK_CUR) == 5);
	CHECK(splice(in, &off, p[1], NULL, 100, 0) == 6 && off == 13);
	CHECK(lseek(in, 0, SEEK_CUR) == 5);
	CHECK(splice(in, &off, p[1], NULL, 100, 0) == 0);
	off = 2;
	CHECK(splice(p[0], NULL, out, &off, 5, 0) == 5 && off == 7);
	CHECK(splice(p[0], NULL, out, NULL, 2, 0) == 2 && lseek(out, 0, SEEK_CUR) == 2);
	CHECK(holds(out, "sphello"));
	CHECK(splice(p[0], NULL, q[1], NULL, 100, 0) == 4 && next_is(q[0], "lice"));
	FAILS(splice(p[0], NULL, q[1], NULL, 1, SPLICE_F_NONBLOCK), EAGAIN);
	CHECK(socketpair(AF_UNIX, SOCK_STREAM, 0, sv) == 0);
	CHECK(write(sv[0], "socket", 6) == 6 && splice(sv[1], NULL, p[1], NULL, 100, 0) == 6);
	CHECK(splice(p[0], NULL, sv[1], NULL, 100, 0) == 6 && next_is(sv[0], "socket"));

	/* A full pipe; a destination that fails loses nothing. */
	memset(buf, 'x', 65536);
	CHECK(write(q[1], buf, 65536) == 65536);
	off = 0;
	FAILS(splice(in, &off, q[1], NULL, 5, SPLICE_F_NONBLOCK), EAGAIN);
	CHECK(off == 0 && write(p[1], "keep", 4) == 4);
	FAILS(splice(p[0], NULL, q[1], NULL, 4, SPLICE_F_NONBLOCK), EAGAIN);
	CHECK(next_is(p[0], "keep"));
	close(q[0]);
	signal(SIGPIPE, SIG_IGN);
	CHECK(write(p[1], "keep", 4) == 4);
	FAILS(splice(p[0], NULL, q[1], NULL, 4, 0), EPIPE);
	CHECK(next_is(p[0], "keep"));
	close(q[1]);

	FAILS(splice(in, NULL, out, NULL, 5, 0), EINVAL);
	FAILS(splice(p[0], NULL, p[1], NULL, 5, 0), EINVAL);
	FAILS(splice(p[0], &off, out, NULL, 5, 0), ESPIPE);
	FAILS(splice(in, NULL, p[1], &off, 5, 0), ESPIPE);
	FAILS(splice(p[1], NULL, out, NULL, 5, 0), EBADF);
	FAILS(splice(in, NULL, p[1], NULL, 5, 64), EINVAL);
	CHECK(splice(-1, NULL, -1, NULL, 0, 0) == 0);
	off = -1;
	FAILS(splice(in, &off, p[1], NULL, 5, 0), EINVAL);
	int app = open("out", O_WRONLY | O_APPEND);
	CHECK(write(p[1], "a", 1) == 1);
	FAILS(splice(p[0], NULL, app, NULL, 1, 0), EINVAL);
	CHECK(next_is(p[0], "a"));

	/* It waits for a writer, and sees the last one go. */
	pid_t c = fork();
	if (c == 0) {
		usleep(50000);
		_exit(write(p[1], "late", 4) != 4);
	}
	close(p[1]);
	CHECK(lseek(out, 0, SEEK_SET) == 0 && ftruncate(out, 0) == 0);
	CHECK(splice(p[0], NULL, out, NULL, 100, 0) == 4 && holds(out, "late"));
	CHECK(waitpid(c, NULL, 0) == c && splice(p[0], NULL, out, NULL, 100, 0) == 0);
	close(p[0]);
	close(sv[0]);
	close(sv[1]);
	close(app);
	close(in);
	close(out);
}

static void tees(void)
{
	int p[2], q[2];

	printf("# tee\n");
	CHECK(pipe(p) == 0 && pipe(q) == 0 && write(p[1], "both", 4) == 4);
	CHECK(tee(p[0], q[1], 3, 0) == 3 && tee(p[0], q[1], 100, 0) == 4);
	CHECK(next_is(q[0], "botboth") && next_is(p[0], "both"));
	FAILS(tee(p[0], q[1], 1, SPLICE_F_NONBLOCK), EAGAIN);
	FAILS(tee(p[0], p[1], 1, 0), EINVAL);
	FAILS(tee(p[0], open("in", O_RDWR), 1, 0), EINVAL);
	FAILS(tee(q[1], p[1], 1, 0), EBADF);
	close(p[1]);
	CHECK(tee(p[0], q[1], 1, 0) == 0);
	close(p[0]);
	close(q[0]);
	close(q[1]);
}

static void ranges(void)
{
	int in = file("in", "0123456789"), out = file("out", "abcdefgh");
	off_t i = 2, o = 1;

	printf("# copy_file_range\n");
	CHECK(copy_range(in, &i, out, &o, 3, 0) == 3 && i == 5 && o == 4);
	CHECK(holds(out, "a234efgh") && lseek(in, 0, SEEK_CUR) == 0 && lseek(out, 0, SEEK_CUR) == 0);
	CHECK(copy_range(in, NULL, out, NULL, 1000, 0) == 10 && holds(out, "0123456789"));
	CHECK(copy_range(in, NULL, out, NULL, 1000, 0) == 0);
	i = 0, o = 12;
	CHECK(copy_range(in, &i, out, &o, 1, 0) == 1);
	CHECK(pread(out, buf, 20, 0) == 13 && memcmp(buf, "0123456789\0\0000", 13) == 0);
	i = 0, o = 5;
	CHECK(copy_range(in, &i, in, &o, 5, 0) == 5 && holds(in, "0123401234"));
	i = 0, o = 2;
	FAILS(copy_range(in, &i, in, &o, 5, 0), EINVAL);
	FAILS(copy_range(in, &i, out, &o, 5, 1), EINVAL);
	int ro = open("in", O_RDONLY), app = open("out", O_WRONLY | O_APPEND), d = open(".", O_RDONLY);
	int p[2];
	FAILS(copy_range(in, NULL, ro, NULL, 1, 0), EBADF);
	FAILS(copy_range(in, NULL, app, NULL, 1, 0), EBADF);
	FAILS(copy_range(d, NULL, out, NULL, 1, 0), EISDIR);
	CHECK(pipe(p) == 0);
	FAILS(copy_range(p[0], NULL, out, NULL, 1, 0), EINVAL);
	close(ro);
	close(app);
	close(d);

	printf("# sendfile\n");
	off_t s = 1;
	CHECK(sendfile(p[1], in, &s, 3) == 3 && s == 4 && next_is(p[0], "123"));
	CHECK(lseek(in, 8, SEEK_SET) == 8 && sendfile(p[1], in, NULL, 100) == 2);
	CHECK(next_is(p[0], "34") && sendfile(p[1], in, NULL, 100) == 0);
	/* A large file through a pipe that takes only some of it: the
	 * offset stands after what went in. */
	memset(buf, 'y', sizeof buf);
	CHECK(pwrite(in, buf, sizeof buf, 0) == sizeof buf && fcntl(p[1], F_SETFL, O_NONBLOCK) == 0);
	s = 0;
	ssize_t n = sendfile(p[1], in, &s, sizeof buf);
	CHECK(n > 0 && n <= 65536 && s == n);
	CHECK(read(p[0], buf, sizeof buf) == n);
	close(p[0]);
	close(p[1]);
	close(in);
	close(out);
}

int main(void)
{
	if (!mkdtemp(dir) || chdir(dir))
		return 1;
	splices();
	tees();
	ranges();
	unlink("in");
	unlink("out");
	rmdir(dir);
	printf("%s\n", failures ? "FAILED" : "PASSED");
	return failures != 0;
}
