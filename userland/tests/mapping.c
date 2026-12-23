/*
 * Phase 4 conformance test: shared mappings and the page cache.
 * `cargo xtask test` runs it on Linux and on SegOS; both must print
 * exactly mapping.expected and exit with 0. Deterministic output only.
 */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/file.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/uio.h>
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

static const char *name = "segos-mapping.tmp";

static void shared_file(void)
{
	printf("# shared file mapping\n");
	int fd = open(name, O_CREAT | O_TRUNC | O_RDWR, 0644);
	CHECK(fd >= 3);
	CHECK(ftruncate(fd, 8192) == 0);
	char *p = mmap(NULL, 8192, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
	CHECK(p != MAP_FAILED);
	/* A store through the mapping is seen by read(). */
	memcpy(p + 4090, "across a page", 13);
	char buf[32] = { 0 };
	CHECK(pread(fd, buf, 13, 4090) == 13);
	CHECK(memcmp(buf, "across a page", 13) == 0);
	/* A write() is seen through the mapping. */
	CHECK(pwrite(fd, "WRITTEN", 7, 100) == 7);
	CHECK(memcmp(p + 100, "WRITTEN", 7) == 0);
	/* A second mapping of the same file shares the pages. */
	char *q = mmap(NULL, 4096, PROT_READ, MAP_SHARED, fd, 4096);
	CHECK(q != MAP_FAILED);
	p[4096 + 7] = 'Z';
	CHECK(q[7] == 'Z');
	CHECK(msync(p, 8192, MS_SYNC) == 0);
	CHECK(munmap(q, 4096) == 0);
	CHECK(munmap(p, 8192) == 0);
	/* After unmapping, the file keeps what was stored. */
	memset(buf, 0, sizeof buf);
	CHECK(pread(fd, buf, 13, 4090) == 13);
	CHECK(memcmp(buf, "across a page", 13) == 0);
	CHECK(pread(fd, buf, 1, 4096 + 7) == 1 && buf[0] == 'Z');
	close(fd);
	/* And a fresh open sees it too. */
	fd = open(name, O_RDONLY);
	struct stat st;
	CHECK(fstat(fd, &st) == 0 && st.st_size == 8192);
	CHECK(pread(fd, buf, 7, 100) == 7 && memcmp(buf, "WRITTEN", 7) == 0);
	close(fd);
}

/* One call moves all of a large buffer: resize2fs, for one, takes a short
 * count from a disk or a file for an error. */
static void large(void)
{
	printf("# large reads and writes\n");
	const size_t size = (5 << 20) + 123;
	char *a = malloc(size), *b = calloc(1, size);
	for (size_t i = 0; i < size; i++)
		a[i] = i * 7 + (i >> 12);
	int fd = open(name, O_CREAT | O_TRUNC | O_RDWR, 0644);
	CHECK(write(fd, a, size) == (ssize_t)size);
	CHECK(pread(fd, b, size, 0) == (ssize_t)size);
	CHECK(memcmp(a, b, size) == 0);
	CHECK(pwrite(fd, a, size, 5) == (ssize_t)size);
	CHECK(lseek(fd, 5, SEEK_SET) == 5);
	memset(b, 0, size);
	CHECK(read(fd, b, size) == (ssize_t)size);
	CHECK(memcmp(a, b, size) == 0);
	struct iovec v[3] = { { a, 10 }, { a + 10, 3 << 20 },
			      { a + 10 + (3 << 20), size - 10 - (3 << 20) } };
	CHECK(lseek(fd, 0, SEEK_SET) == 0);
	CHECK(writev(fd, v, 3) == (ssize_t)size);
	CHECK(lseek(fd, 0, SEEK_SET) == 0);
	for (int i = 0; i < 3; i++)
		v[i].iov_base = b + ((char *)v[i].iov_base - a);
	memset(b, 0, size);
	CHECK(readv(fd, v, 3) == (ssize_t)size);
	CHECK(memcmp(a, b, size) == 0);
	/* The system calls themselves: glibc has a stand-in for them. */
	CHECK(syscall(SYS_pwritev, fd, v, 3, 0L, 0L) == (ssize_t)size);
	memset(b, 0, size);
	CHECK(syscall(SYS_preadv, fd, v, 3, 0L, 0L) == (ssize_t)size);
	CHECK(memcmp(a, b, size) == 0);
	CHECK(syscall(SYS_preadv, fd, v, 3, -1L, -1L) == -1 && errno == EINVAL);
	/* The file ends five bytes on. */
	CHECK(read(fd, b, size) == 5);
	close(fd);

	/* A pipe takes it all too, and readv() does not wait for more once it
	 * has something. */
	int p[2];
	CHECK(pipe(p) == 0);
	pid_t child = fork();
	if (child == 0) {
		close(p[0]);
		_exit(write(p[1], a, size) != (ssize_t)size);
	}
	size_t got = 0;
	memset(b, 0, size);
	while (got < size) {
		ssize_t n = read(p[0], b + got, size - got);
		if (n <= 0)
			break;
		got += n;
	}
	int status;
	CHECK(got == size && memcmp(a, b, size) == 0);
	CHECK(waitpid(child, &status, 0) == child && status == 0);
	CHECK(write(p[1], "0123456789", 10) == 10);
	v[0].iov_len = 10;
	CHECK(readv(p[0], v, 3) == 10);
	close(p[0]);
	close(p[1]);
	free(a);
	free(b);
}

static void shared_fork(void)
{
	printf("# shared across fork\n");
	int *anon = mmap(NULL, 4096, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
	CHECK(anon != MAP_FAILED);
	int *priv = mmap(NULL, 4096, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
	CHECK(priv != MAP_FAILED);
	int fd = open(name, O_RDWR);
	char *file = mmap(NULL, 4096, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
	CHECK(file != MAP_FAILED);
	anon[0] = 1;
	priv[0] = 1;
	pid_t child = fork();
	if (child == 0) {
		anon[0] = 42;
		priv[0] = 42;
		file[0] = 'C';
		_exit(0);
	}
	int status = -1;
	CHECK(waitpid(child, &status, 0) == child && WIFEXITED(status));
	CHECK(anon[0] == 42); /* the child's store is seen */
	CHECK(priv[0] == 1);  /* a private mapping was copied */
	CHECK(file[0] == 'C');
	munmap(file, 4096);
	char c = 0;
	CHECK(pread(fd, &c, 1, 0) == 1 && c == 'C');
	close(fd);
	munmap(anon, 4096);
	munmap(priv, 4096);
}

static void remap(void)
{
	printf("# mremap (a growing wl_shm pool)\n");
	int fd = memfd_create("pool", MFD_CLOEXEC);
	CHECK(fd >= 3);
	CHECK(fallocate(fd, 0, 0, 4096) == 0);
	char *server = mmap(NULL, 4096, PROT_READ, MAP_SHARED, fd, 0);
	CHECK(server != MAP_FAILED);
	/* The client grows the pool and draws into the new part... */
	CHECK(fallocate(fd, 0, 0, 3 * 4096) == 0);
	struct stat st;
	CHECK(fstat(fd, &st) == 0 && st.st_size == 3 * 4096);
	char *client = mmap(NULL, 3 * 4096, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
	CHECK(client != MAP_FAILED);
	client[0] = 'A';
	client[2 * 4096 + 5] = 'B';
	/* ...and the server's grown mapping shows it. */
	char *grown = mremap(server, 4096, 3 * 4096, MREMAP_MAYMOVE);
	CHECK(grown != MAP_FAILED);
	CHECK(grown[0] == 'A' && grown[2 * 4096 + 5] == 'B');
	client[2 * 4096 + 6] = 'C';
	CHECK(grown[2 * 4096 + 6] == 'C');
	CHECK(mremap(grown, 3 * 4096, 4096, 0) == grown);
	CHECK(grown[0] == 'A');
	munmap(grown, 4096);
	munmap(client, 3 * 4096);
	close(fd);
	/* Private anonymous memory keeps its contents when it moves. */
	char *p = mmap(NULL, 4096, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
	CHECK(p != MAP_FAILED);
	p[100] = 42;
	char *q = mremap(p, 4096, 1 << 20, MREMAP_MAYMOVE);
	CHECK(q != MAP_FAILED);
	CHECK(q[100] == 42 && q[(1 << 20) - 1] == 0);
	CHECK(munmap(q, 1 << 20) == 0);
}

static void in_core(void)
{
	printf("# mincore\n");
	unsigned char v[2] = { 0, 0 };
	char *p = mmap(NULL, 3 * 4096, PROT_READ | PROT_WRITE,
		       MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
	memset(p, 1, 3 * 4096);
	CHECK(mincore(p, 4097, v) == 0 && (v[0] & 1) && (v[1] & 1));
	CHECK(mincore(p + 1, 1, v) == -1 && errno == EINVAL);
	CHECK(mincore(p, 4096, (void *)8) == -1 && errno == EFAULT);
	munmap(p + 4096, 4096);
	CHECK(mincore(p, 2 * 4096, v) == -1 && errno == ENOMEM);
	munmap(p, 3 * 4096);
}

static void locks(void)
{
	printf("# flock\n");
	int a = open(name, O_RDWR);
	int b = open(name, O_RDWR);
	CHECK(flock(a, LOCK_EX | LOCK_NB) == 0);
	CHECK(flock(b, LOCK_EX | LOCK_NB) == -1 && errno == EWOULDBLOCK);
	CHECK(flock(b, LOCK_SH | LOCK_NB) == -1 && errno == EWOULDBLOCK);
	/* The lock belongs to the open file, which a dup shares. */
	int c = dup(a);
	close(a);
	CHECK(flock(b, LOCK_SH | LOCK_NB) == -1 && errno == EWOULDBLOCK);
	close(c);
	CHECK(flock(b, LOCK_SH | LOCK_NB) == 0);
	int d = open(name, O_RDONLY);
	CHECK(flock(d, LOCK_SH | LOCK_NB) == 0);
	CHECK(flock(d, LOCK_EX | LOCK_NB) == -1 && errno == EWOULDBLOCK);
	CHECK(flock(b, LOCK_UN) == 0);
	CHECK(flock(d, LOCK_EX | LOCK_NB) == 0);
	close(b);
	close(d);
}

/* madvise: what it must do, not only accept. */
static int all(const char *p, size_t n, char c)
{
	while (n--)
		if (*p++ != c)
			return 0;
	return 1;
}

static void advice(void)
{
	size_t pg = 4096;
	int st;

	printf("# madvise\n");
	char *p = mmap(NULL, 8 * pg, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
	memset(p, 'a', 8 * pg);
	CHECK(madvise(p + pg, 2 * pg, MADV_DONTNEED) == 0);
	CHECK(all(p, pg, 'a') && all(p + pg, 2 * pg, 0) && all(p + 3 * pg, 5 * pg, 'a'));
	/* Its length is rounded up; its address must be a page's. */
	CHECK(madvise(p + 4 * pg, 1, MADV_DONTNEED) == 0 && all(p + 4 * pg, pg, 0));
	CHECK(madvise(p + 1, pg, MADV_DONTNEED) == -1 && errno == EINVAL);
	CHECK(madvise(p, 0, MADV_DONTNEED) == 0 && p[0] == 'a');
	CHECK(madvise(p, pg, 1000) == -1 && errno == EINVAL);
	/* Around a hole: done, then ENOMEM. */
	munmap(p + 6 * pg, pg);
	CHECK(madvise(p + 5 * pg, 3 * pg, MADV_DONTNEED) == -1 && errno == ENOMEM);
	CHECK(all(p + 5 * pg, pg, 0) && all(p + 7 * pg, pg, 0));
	/* Copy-on-write pages: the other process keeps its own. */
	memset(p, 'b', 2 * pg);
	pid_t c = fork();
	if (c == 0)
		_exit(!(madvise(p, 2 * pg, MADV_DONTNEED) == 0 && all(p, 2 * pg, 0)));
	CHECK(waitpid(c, &st, 0) == c && st == 0 && all(p, 2 * pg, 'b'));
	/* What a child gets. */
	CHECK(madvise(p, pg, MADV_WIPEONFORK) == 0);
	c = fork();
	if (c == 0)
		_exit(!(all(p, pg, 0) && all(p + pg, pg, 'b')));
	CHECK(waitpid(c, &st, 0) == c && st == 0 && all(p, pg, 'b'));
	CHECK(madvise(p, pg, MADV_KEEPONFORK) == 0);
	CHECK(madvise(p + pg, pg, MADV_DONTFORK) == 0);
	c = fork();
	if (c == 0)
		_exit(!(all(p, pg, 'b') && msync(p + pg, pg, MS_ASYNC) == -1 && errno == ENOMEM));
	CHECK(waitpid(c, &st, 0) == c && st == 0);
	munmap(p, 8 * pg);

	/* A private file mapping shows the file again; a shared one is the
	 * file. */
	int fd = open("segos-advice.tmp", O_CREAT | O_TRUNC | O_RDWR, 0644);
	CHECK(write(fd, "file", 4) == 4);
	p = mmap(NULL, pg, PROT_READ | PROT_WRITE, MAP_PRIVATE, fd, 0);
	memcpy(p, "mine", 4);
	CHECK(madvise(p, pg, MADV_FREE) == -1 && errno == EINVAL);
	CHECK(madvise(p, pg, MADV_DONTNEED) == 0 && memcmp(p, "file", 4) == 0);
	munmap(p, pg);
	p = mmap(NULL, pg, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
	memcpy(p, "ours", 4);
	CHECK(madvise(p, pg, MADV_WIPEONFORK) == -1 && errno == EINVAL);
	CHECK(madvise(p, pg, MADV_DONTNEED) == 0 && memcmp(p, "ours", 4) == 0);
	munmap(p, pg);
	close(fd);
	unlink("segos-advice.tmp");
}

static void errors(void)
{
	printf("# errors\n");
	int fd = open(name, O_RDONLY);
	CHECK(mmap(NULL, 4096, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0) == MAP_FAILED &&
	      errno == EACCES);
	/* A private writable mapping of a read-only file is fine. */
	char *p = mmap(NULL, 4096, PROT_READ | PROT_WRITE, MAP_PRIVATE, fd, 0);
	CHECK(p != MAP_FAILED);
	p[0] = 'P';
	char c = 0;
	CHECK(pread(fd, &c, 1, 0) == 1 && c == 'C'); /* the file is unchanged */
	munmap(p, 4096);
	close(fd);
	CHECK(unlink(name) == 0);
}

/* A running program's file: its data is the process's own copy, and
 * nobody may write it. */
static char mark[] = "segos-data-from-the-file";

static void own_program(void)
{
	printf("# the running program\n");
	mark[0] = 'S';
	int fd = open("/proc/self/exe", O_RDONLY);
	struct stat st;
	CHECK(fd >= 0 && fstat(fd, &st) == 0);
	char *file = mmap(NULL, st.st_size, PROT_READ, MAP_PRIVATE, fd, 0);
	CHECK(file != MAP_FAILED);
	char *at = memmem(file, st.st_size, mark + 1, sizeof mark - 1);
	CHECK(at != NULL && at[-1] == 's');
	munmap(file, st.st_size);
	close(fd);
	CHECK(open("/proc/self/exe", O_WRONLY) == -1 && errno == ETXTBSY);
	CHECK(open("/proc/self/exe", O_RDWR) == -1 && errno == ETXTBSY);
	CHECK(truncate("/proc/self/exe", 0) == -1 && errno == ETXTBSY);
}

int main(void)
{
	CHECK(chdir("/tmp") == 0);
	shared_file();
	large();
	shared_fork();
	remap();
	in_core();
	locks();
	advice();
	errors();
	own_program();
	printf("%s\n", failures ? "FAILED" : "PASSED");
	return failures != 0;
}
