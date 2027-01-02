/*
 * Phase 8 conformance test: pseudo-terminals, as terminal emulators use
 * them: posix_openpt, unlockpt and ptsname; a locked slave; the slave's
 * line discipline (canonical input, echo, output's \n to \r\n, raw
 * mode; the newer struct termios2); the window size set on the master; hangups both ways; and a
 * slave becoming a new session's controlling terminal (/dev/tty).
 * `cargo xtask test` runs it on Linux and on SegOS; both must print
 * exactly pty.expected and exit with 0.
 */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/epoll.h>
#include <sys/ioctl.h>
#include <sys/stat.h>
#include <sys/sysmacros.h>
#include <sys/wait.h>
#include <termios.h>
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

/* Reads up to n bytes from fd, waiting up to two seconds for each part
 * (Linux moves pty data through a work queue). */
static int rd(int fd, char *buf, int n)
{
	int got = 0;
	while (got < n) {
		struct pollfd p = {fd, POLLIN, 0};
		if (poll(&p, 1, 2000) != 1)
			break;
		int r = read(fd, buf + got, n - got);
		if (r <= 0)
			break;
		got += r;
	}
	buf[got] = 0;
	return got;
}

/* A new pair: the master's fd, the slave's name in `name`. */
static int pair(char *name, int unlock)
{
	int m = posix_openpt(O_RDWR | O_NOCTTY);
	if (m < 0)
		return -1;
	if (grantpt(m) || (unlock && unlockpt(m)))
		return -1;
	strcpy(name, ptsname(m));
	return m;
}

static void opening(void)
{
	char name[64], buf[64];
	struct stat st;
	int m = pair(name, 0);
	CHECK(m >= 0);
	CHECK(strncmp(name, "/dev/pts/", 9) == 0);
	CHECK(open(name, O_RDWR | O_NOCTTY) == -1 && errno == EIO);
	CHECK(ioctl(m, TIOCGPTPEER, O_RDWR) == -1 && errno == EIO);
	CHECK(unlockpt(m) == 0);
	CHECK(fstat(m, &st) == 0 && S_ISCHR(st.st_mode) &&
	      major(st.st_rdev) == 5 && minor(st.st_rdev) == 2);
	int s = open(name, O_RDWR | O_NOCTTY);
	CHECK(s >= 0);
	CHECK(fstat(s, &st) == 0 && S_ISCHR(st.st_mode) &&
	      major(st.st_rdev) == 136 &&
	      minor(st.st_rdev) == (unsigned)atoi(name + 9));
	CHECK(isatty(s) && isatty(m));
	CHECK(ttyname(s) && strcmp(ttyname(s), name) == 0);

	printf("# the line discipline\n");
	CHECK(write(m, "hi\n", 3) == 3);
	CHECK(rd(s, buf, 3) == 3 && strcmp(buf, "hi\n") == 0);
	CHECK(rd(m, buf, 4) == 4 && strcmp(buf, "hi\r\n") == 0);
	CHECK(write(s, "out\n", 4) == 4);
	CHECK(rd(m, buf, 5) == 5 && strcmp(buf, "out\r\n") == 0);
	struct termios t;
	CHECK(tcgetattr(s, &t) == 0 && (t.c_lflag & ICANON) && (t.c_lflag & ECHO));
	cfmakeraw(&t);
	CHECK(tcsetattr(s, TCSANOW, &t) == 0);
	CHECK(write(m, "x\r", 2) == 2);
	CHECK(rd(s, buf, 2) == 2 && strcmp(buf, "x\r") == 0);
	struct pollfd p = {m, POLLIN, 0};
	CHECK(poll(&p, 1, 200) == 0);
	CHECK(write(s, "a\nb", 3) == 3);
	CHECK(rd(m, buf, 3) == 3 && strcmp(buf, "a\nb") == 0);

	printf("# termios2\n");
	struct {
		unsigned c_iflag, c_oflag, c_cflag, c_lflag;
		unsigned char c_line, c_cc[19];
		unsigned c_ispeed, c_ospeed;
	} t2;
	memset(&t2, 0x55, sizeof t2);
	CHECK(ioctl(s, _IOR('T', 0x2a, t2), &t2) == 0);
	CHECK(t2.c_iflag == t.c_iflag && t2.c_lflag == t.c_lflag && t2.c_cc[VMIN] == 1);
	CHECK(t2.c_ispeed == 38400 && t2.c_ospeed == 38400);
	t2.c_lflag |= ICANON | ECHO;
	t2.c_cflag = (t2.c_cflag & ~010017) | B115200;
	CHECK(ioctl(s, _IOW('T', 0x2b, t2), &t2) == 0);
	CHECK(tcgetattr(s, &t) == 0 && (t.c_lflag & ICANON) && cfgetospeed(&t) == B115200);
	CHECK(ioctl(s, _IOR('T', 0x2a, t2), &t2) == 0 && t2.c_ispeed == 115200 && t2.c_ospeed == 115200);
	t2.c_cflag = (t2.c_cflag & ~010017) | 010000;
	t2.c_ispeed = t2.c_ospeed = 12345;
	t2.c_lflag &= ~(ICANON | ECHO);
	CHECK(ioctl(s, _IOW('T', 0x2c, t2), &t2) == 0 && ioctl(s, _IOW('T', 0x2d, t2), &t2) == 0);
	CHECK(ioctl(s, _IOR('T', 0x2a, t2), &t2) == 0 && t2.c_ospeed == 12345);
	CHECK(tcgetattr(s, &t) == 0 && !(t.c_lflag & ICANON));

	printf("# window size\n");
	struct winsize w = {30, 100, 0, 0}, w2;
	CHECK(ioctl(m, TIOCSWINSZ, &w) == 0);
	CHECK(ioctl(s, TIOCGWINSZ, &w2) == 0 && w2.ws_row == 30 && w2.ws_col == 100);

	printf("# TIOCGPTPEER\n");
	int peer = ioctl(m, TIOCGPTPEER, O_RDWR | O_CLOEXEC);
	CHECK(peer >= 0);
	CHECK(peer >= 0 && isatty(peer));
	CHECK(peer >= 0 && (fcntl(peer, F_GETFD) & FD_CLOEXEC));
	CHECK(peer >= 0 && write(m, "peer\n", 5) == 5);
	CHECK(peer >= 0 && rd(peer, buf, 5) == 5 && strcmp(buf, "peer\n") == 0);
	if (peer >= 0)
		close(peer);

	printf("# hangups\n");
	close(s);
	p.revents = 0;
	CHECK(poll(&p, 1, 1000) == 1 && (p.revents & POLLHUP));
	CHECK(read(m, buf, 8) == -1 && errno == EIO);
	close(m);
	m = pair(name, 1);
	s = open(name, O_RDWR | O_NOCTTY);
	CHECK(m >= 0 && s >= 0);
	close(m);
	CHECK(read(s, buf, 8) == 0);
	CHECK(write(s, "x", 1) == -1 && errno == EIO);
	close(s);
}

/* What was typed before the mode changed is read first, in its order. */
static void switching(void)
{
	char name[64], buf[64];
	struct termios cooked, raw;
	int m = pair(name, 1), s = open(name, O_RDWR | O_NOCTTY);
	CHECK(m >= 0 && s >= 0 && tcgetattr(s, &cooked) == 0);
	cooked.c_lflag &= ~ECHO;
	raw = cooked;
	raw.c_lflag &= ~ICANON;
	raw.c_cc[VMIN] = 1;
	raw.c_cc[VTIME] = 0;
	struct pollfd p = {s, POLLIN, 0};
	CHECK(tcsetattr(s, TCSANOW, &cooked) == 0);
	CHECK(write(m, "one\ntw", 6) == 6 && poll(&p, 1, 2000) == 1);
	usleep(50000);
	CHECK(tcsetattr(s, TCSANOW, &raw) == 0);
	CHECK(write(m, "o", 1) == 1);
	CHECK(rd(s, buf, 7) == 7 && strcmp(buf, "one\ntwo") == 0);
	CHECK(write(m, "abc", 3) == 3 && poll(&p, 1, 2000) == 1);
	usleep(50000);
	CHECK(tcsetattr(s, TCSANOW, &cooked) == 0);
	CHECK(write(m, "def\n", 4) == 4);
	CHECK(rd(s, buf, 7) == 7 && strcmp(buf, "abcdef\n") == 0);

	/* The same while the bytes come in: none is lost or overtaken. */
	pid_t pid = fork();
	if (pid == 0) {
		for (int i = 0; i < 4000; i++) {
			char c = i % 40 == 39 ? '\n' : 'a' + i % 26;
			if (write(m, &c, 1) != 1)
				_exit(1);
			if (i % 200 == 199)
				usleep(2000);
		}
		_exit(0);
	}
	int wrong = 0, got = 0;
	for (int turn = 0; got < 4000; turn++) {
		tcsetattr(s, TCSANOW, turn % 2 ? &cooked : &raw);
		if (poll(&p, 1, turn % 2 ? 1 : 2000) != 1) {
			if (turn % 2)
				continue;
			break;
		}
		int n = read(s, buf, 7);
		for (int i = 0; i < n; i++, got++)
			wrong += buf[i] != (got % 40 == 39 ? '\n' : 'a' + got % 26);
	}
	int status;
	CHECK(got == 4000 && wrong == 0);
	CHECK(waitpid(pid, &status, 0) == pid && status == 0);
	close(s);
	close(m);
}

static void session(void)
{
	char name[64];
	int m = pair(name, 1);
	CHECK(m >= 0);
	pid_t pid = fork();
	if (pid == 0) {
		int bad = 0;
		setsid();
		if (open("/dev/tty", O_RDWR) != -1)
			bad |= 1;
		int s = open(name, O_RDWR);
		if (s < 0)
			bad |= 2;
		int t = open("/dev/tty", O_RDWR);
		if (t < 0)
			bad |= 4;
		if (tcgetpgrp(s) != getpid())
			bad |= 8;
		if (write(t, "via tty\n", 8) != 8)
			bad |= 16;
		_exit(bad);
	}
	int status;
	char buf[64];
	CHECK(waitpid(pid, &status, 0) == pid && WIFEXITED(status) &&
	      WEXITSTATUS(status) == 0);
	CHECK(rd(m, buf, 9) == 9 && strcmp(buf, "via tty\r\n") == 0);
	close(m);
}

/* Edge-triggered: what comes after all was read is news, though nobody
 * asked in between, for the master and for the terminal. */
static void edges(void)
{
	char name[64], buf[64];
	int m = pair(name, 1), s = open(name, O_RDWR | O_NOCTTY);
	int ep = epoll_create1(0), from[2] = {s, m}, to[2] = {m, s};
	for (int i = 0; i < 2; i++) {
		struct epoll_event e = {.events = EPOLLIN | EPOLLET, .data.fd = to[i]}, got;
		CHECK(epoll_ctl(ep, EPOLL_CTL_ADD, to[i], &e) == 0);
		CHECK(write(from[i], "1\n", 2) == 2);
		CHECK(epoll_wait(ep, &got, 1, 2000) == 1 && got.data.fd == to[i]);
		CHECK(epoll_wait(ep, &got, 1, 0) == 0);
		CHECK(rd(to[i], buf, 3 - i) == 3 - i);
		CHECK(write(from[i], "2\n", 2) == 2);
		CHECK(epoll_wait(ep, &got, 1, 2000) == 1 && got.data.fd == to[i]);
		CHECK(epoll_ctl(ep, EPOLL_CTL_DEL, to[i], NULL) == 0);
	}
	close(ep);
	close(s);
	close(m);
}

int main(void)
{
	setvbuf(stdout, NULL, _IOLBF, 0);
	printf("# opening a pair\n");
	opening();
	printf("# changing the mode\n");
	switching();
	printf("# a controlling terminal\n");
	session();
	printf("# edges\n");
	edges();
	printf("%s\n", failures ? "FAILED" : "PASSED");
	return failures ? 1 : 0;
}
