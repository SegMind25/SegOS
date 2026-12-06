/*
 * Phase 8 conformance test: io_uring, the part programs use for files
 * (libuv's file system calls): io_uring_setup's sizes and rings, mapped
 * at Linux's offsets; NOP, OPENAT, WRITE and READ (at an offset and at
 * the file position), WRITEV and READV, FSYNC, STATX, CLOSE,
 * MKDIRAT/RENAMEAT/UNLINKAT; errors in completions; linked entries;
 * IOSQE_CQE_SKIP_SUCCESS; the ring descriptor's poll and name; and
 * IORING_REGISTER_PROBE. `cargo xtask test` runs it on Linux and on
 * SegOS; both must print exactly uring.expected and exit with 0.
 */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/uio.h>
#include <unistd.h>

/* musl has no <linux/io_uring.h>: what is used of it, as Linux
 * defines it. */
struct io_sqring_offsets {
	uint32_t head, tail, ring_mask, ring_entries, flags, dropped, array, resv1;
	uint64_t user_addr;
};
struct io_cqring_offsets {
	uint32_t head, tail, ring_mask, ring_entries, overflow, cqes, flags, resv1;
	uint64_t user_addr;
};
struct io_uring_params {
	uint32_t sq_entries, cq_entries, flags, sq_thread_cpu, sq_thread_idle, features, wq_fd;
	uint32_t resv[3];
	struct io_sqring_offsets sq_off;
	struct io_cqring_offsets cq_off;
};
struct io_uring_sqe {
	uint8_t opcode, flags;
	uint16_t ioprio;
	int32_t fd;
	union {
		uint64_t off, addr2;
	};
	union {
		uint64_t addr;
		uint64_t splice_off_in;
	};
	uint32_t len;
	union {
		uint32_t rw_flags, fsync_flags, open_flags, statx_flags, unlink_flags;
	};
	uint64_t user_data;
	uint64_t pad[3];
};
struct io_uring_cqe {
	uint64_t user_data;
	int32_t res;
	uint32_t flags;
};
struct io_uring_probe_op {
	uint8_t op, resv;
	uint16_t flags;
	uint32_t resv2;
};
struct io_uring_probe {
	uint8_t last_op, ops_len;
	uint16_t resv;
	uint32_t resv2[3];
	struct io_uring_probe_op ops[];
};
_Static_assert(sizeof(struct io_uring_params) == 120, "params");
_Static_assert(sizeof(struct io_uring_sqe) == 64, "sqe");
#define IORING_SETUP_CQSIZE (1U << 3)
#define IORING_SETUP_CLAMP (1U << 4)
#define IORING_ENTER_GETEVENTS (1U << 0)
#define IORING_OFF_SQ_RING 0ULL
#define IORING_OFF_SQES 0x10000000ULL
#define IORING_FSYNC_DATASYNC (1U << 0)
#define IOSQE_IO_LINK (1U << 2)
#define IOSQE_CQE_SKIP_SUCCESS (1U << 6)
#define IORING_REGISTER_PROBE 8
#define IO_URING_OP_SUPPORTED (1U << 0)
enum {
	IORING_OP_NOP, IORING_OP_READV, IORING_OP_WRITEV, IORING_OP_FSYNC,
	IORING_OP_READ_FIXED, IORING_OP_WRITE_FIXED, IORING_OP_POLL_ADD,
	IORING_OP_POLL_REMOVE, IORING_OP_SYNC_FILE_RANGE, IORING_OP_SENDMSG,
	IORING_OP_RECVMSG, IORING_OP_TIMEOUT, IORING_OP_TIMEOUT_REMOVE,
	IORING_OP_ACCEPT, IORING_OP_ASYNC_CANCEL, IORING_OP_LINK_TIMEOUT,
	IORING_OP_CONNECT, IORING_OP_FALLOCATE, IORING_OP_OPENAT, IORING_OP_CLOSE,
	IORING_OP_FILES_UPDATE, IORING_OP_STATX, IORING_OP_READ, IORING_OP_WRITE,
	IORING_OP_FADVISE, IORING_OP_MADVISE, IORING_OP_SEND, IORING_OP_RECV,
	IORING_OP_OPENAT2, IORING_OP_EPOLL_CTL, IORING_OP_SPLICE,
	IORING_OP_PROVIDE_BUFFERS, IORING_OP_REMOVE_BUFFERS, IORING_OP_TEE,
	IORING_OP_SHUTDOWN, IORING_OP_RENAMEAT, IORING_OP_UNLINKAT,
	IORING_OP_MKDIRAT, IORING_OP_SYMLINKAT, IORING_OP_LINKAT,
};
#ifndef SYS_io_uring_setup
#define SYS_io_uring_setup 425
#define SYS_io_uring_enter 426
#define SYS_io_uring_register 427
#endif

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

static int setup(unsigned entries, struct io_uring_params *p)
{
	return syscall(SYS_io_uring_setup, entries, p);
}

static int enter(int fd, unsigned submit, unsigned wait, unsigned flags)
{
	return syscall(SYS_io_uring_enter, fd, submit, wait, flags, NULL, 0);
}

struct ring {
	int fd;
	struct io_uring_params p;
	unsigned char *sq, *cq;
	struct io_uring_sqe *sqes;
};

static struct ring r;

#define U32(base, off) (*(volatile unsigned *)((base) + (off)))

static int ring_init(unsigned entries)
{
	memset(&r.p, 0, sizeof r.p);
	r.fd = setup(entries, &r.p);
	if (r.fd < 0)
		return -1;
	size_t sq_len = r.p.sq_off.array + r.p.sq_entries * 4;
	size_t cq_len = r.p.cq_off.cqes + r.p.cq_entries * sizeof(struct io_uring_cqe);
	size_t len = sq_len > cq_len ? sq_len : cq_len;
	r.sq = mmap(NULL, len, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_POPULATE, r.fd,
		    IORING_OFF_SQ_RING);
	r.cq = r.sq;
	r.sqes = mmap(NULL, r.p.sq_entries * sizeof(struct io_uring_sqe), PROT_READ | PROT_WRITE,
		      MAP_SHARED | MAP_POPULATE, r.fd, IORING_OFF_SQES);
	return r.sq == MAP_FAILED || r.sqes == MAP_FAILED ? -1 : 0;
}

/* The next free submission entry, cleared. */
static struct io_uring_sqe *get_sqe(void)
{
	unsigned tail = U32(r.sq, r.p.sq_off.tail);
	unsigned idx = tail & U32(r.sq, r.p.sq_off.ring_mask);
	struct io_uring_sqe *s = &r.sqes[idx];
	memset(s, 0, sizeof *s);
	((unsigned *)(r.sq + r.p.sq_off.array))[idx] = idx;
	__atomic_store_n((unsigned *)(r.sq + r.p.sq_off.tail), tail + 1, __ATOMIC_RELEASE);
	return s;
}

static struct io_uring_sqe *prep(int op, int fd, unsigned long long addr, unsigned len,
				 unsigned long long off, unsigned long long data)
{
	struct io_uring_sqe *s = get_sqe();
	s->opcode = op;
	s->fd = fd;
	s->addr = addr;
	s->len = len;
	s->off = off;
	s->user_data = data;
	return s;
}

static unsigned ready(void)
{
	return __atomic_load_n((unsigned *)(r.cq + r.p.cq_off.tail), __ATOMIC_ACQUIRE) -
	       U32(r.cq, r.p.cq_off.head);
}

/* Takes the next completion: its result, or -999 if there is none or
 * it is not `data`'s. */
static int reap(unsigned long long data)
{
	if (ready() == 0)
		return -999;
	unsigned head = U32(r.cq, r.p.cq_off.head);
	struct io_uring_cqe *c = (struct io_uring_cqe *)(r.cq + r.p.cq_off.cqes) +
				 (head & U32(r.cq, r.p.cq_off.ring_mask));
	int res = c->user_data == data ? c->res : -999;
	__atomic_store_n((unsigned *)(r.cq + r.p.cq_off.head), head + 1, __ATOMIC_RELEASE);
	return res;
}

/* Submits what is queued and reaps one completion for `data`. */
static int one(unsigned long long data)
{
	if (enter(r.fd, 1, 1, IORING_ENTER_GETEVENTS) != 1)
		return -998;
	return reap(data);
}

static char dir[] = "/tmp/uringXXXXXX";
static char path[64], path2[64], sub[64];

static void sizes(void)
{
	struct io_uring_params p;
	memset(&p, 0, sizeof p);
	CHECK(setup(0, &p) == -1 && errno == EINVAL);
	CHECK(setup(40000, &p) == -1 && errno == EINVAL);
	memset(&p, 0, sizeof p);
	int fd = setup(3, &p);
	CHECK(fd >= 0 && p.sq_entries == 4 && p.cq_entries == 8);
	CHECK((p.features & 15) == 15);
	CHECK(fcntl(fd, F_GETFD) == FD_CLOEXEC);
	close(fd);
	memset(&p, 0, sizeof p);
	p.flags = IORING_SETUP_CLAMP;
	fd = setup(40000, &p);
	CHECK(fd >= 0 && p.sq_entries == 32768 && p.cq_entries == 65536);
	close(fd);
	memset(&p, 0, sizeof p);
	p.flags = IORING_SETUP_CQSIZE;
	p.cq_entries = 2;
	CHECK(setup(4, &p) == -1 && errno == EINVAL);
	p.cq_entries = 100;
	fd = setup(4, &p);
	CHECK(fd >= 0 && p.cq_entries == 128);
	close(fd);
	memset(&p, 0, sizeof p);
	p.resv[0] = 1;
	CHECK(setup(4, &p) == -1 && errno == EINVAL);
	CHECK(enter(0, 0, 0, 0) == -1 && errno == EOPNOTSUPP);
}

static void files(void)
{
	char buf[32], b1[4], b2[8];
	/* struct statx (not in every musl): stx_size is at byte 40. */
	uint64_t stx[32];
	CHECK(ring_init(4) == 0);
	CHECK(U32(r.sq, r.p.sq_off.ring_entries) == 4 && U32(r.cq, r.p.cq_off.ring_entries) == 8);
	CHECK(enter(r.fd, 0, 0, 1u << 15) == -1 && errno == EINVAL);
	prep(IORING_OP_NOP, 0, 0, 0, 0, 42);
	CHECK(one(42) == 0);
	CHECK(enter(r.fd, 1, 0, 0) == 0);
	/* Files: open, write at the position, read at an offset. */
	struct io_uring_sqe *s = prep(IORING_OP_OPENAT, AT_FDCWD, (unsigned long)path, 0644, 0, 1);
	s->open_flags = O_RDWR | O_CREAT | O_TRUNC;
	int fd = one(1);
	CHECK(fd >= 0);
	prep(IORING_OP_WRITE, fd, (unsigned long)"hello ring", 10, -1ULL, 2);
	CHECK(one(2) == 10);
	CHECK(lseek(fd, 0, SEEK_CUR) == 10);
	prep(IORING_OP_READ, fd, (unsigned long)buf, 4, 6, 3);
	CHECK(one(3) == 4 && memcmp(buf, "ring", 4) == 0);
	CHECK(lseek(fd, 0, SEEK_CUR) == 10);
	lseek(fd, 0, SEEK_SET);
	prep(IORING_OP_READ, fd, (unsigned long)buf, 5, -1ULL, 4);
	CHECK(one(4) == 5 && memcmp(buf, "hello", 5) == 0 && lseek(fd, 0, SEEK_CUR) == 5);
	/* Vectors, at an offset. */
	struct iovec w[2] = {{"ab", 2}, {"cdefgh", 6}};
	prep(IORING_OP_WRITEV, fd, (unsigned long)w, 2, 10, 5);
	CHECK(one(5) == 8);
	struct iovec v[2] = {{b1, 4}, {b2, 8}};
	prep(IORING_OP_READV, fd, (unsigned long)v, 2, 8, 6);
	CHECK(one(6) == 10 && memcmp(b1, "ngab", 4) == 0 && memcmp(b2, "cdefgh", 6) == 0);
	prep(IORING_OP_FSYNC, fd, 0, 0, 0, 7);
	CHECK(one(7) == 0);
	s = prep(IORING_OP_FSYNC, fd, 0, 0, 0, 7);
	s->fsync_flags = IORING_FSYNC_DATASYNC;
	CHECK(one(7) == 0);
	s = prep(IORING_OP_STATX, AT_FDCWD, (unsigned long)path, 0x200 /* STATX_SIZE */, (unsigned long)stx, 8);
	s->statx_flags = 0;
	CHECK(one(8) == 0 && stx[5] == 18);
	prep(IORING_OP_CLOSE, fd, 0, 0, 0, 9);
	CHECK(one(9) == 0);
	CHECK(fcntl(fd, F_GETFD) == -1 && errno == EBADF);
	/* Errors come back in the completion. */
	prep(IORING_OP_READ, fd, (unsigned long)buf, 4, 0, 10);
	CHECK(one(10) == -EBADF);
	prep(200, 0, 0, 0, 0, 11);
	CHECK(one(11) == -EINVAL);
	/* Directories and names. */
	prep(IORING_OP_MKDIRAT, AT_FDCWD, (unsigned long)sub, 0755, 0, 12);
	CHECK(one(12) == 0);
	prep(IORING_OP_MKDIRAT, AT_FDCWD, (unsigned long)sub, 0755, 0, 12);
	CHECK(one(12) == -EEXIST);
	prep(IORING_OP_RENAMEAT, AT_FDCWD, (unsigned long)path, AT_FDCWD, (unsigned long)path2, 13);
	CHECK(one(13) == 0 && access(path, F_OK) == -1 && access(path2, F_OK) == 0);
	prep(IORING_OP_UNLINKAT, AT_FDCWD, (unsigned long)path2, 0, 0, 14);
	CHECK(one(14) == 0 && access(path2, F_OK) == -1);
	s = prep(IORING_OP_UNLINKAT, AT_FDCWD, (unsigned long)sub, 0, 0, 15);
	s->unlink_flags = AT_REMOVEDIR;
	CHECK(one(15) == 0);
}

static void chains(void)
{
	char buf[4];
	/* A failure cancels the rest of its chain. */
	struct io_uring_sqe *s = prep(IORING_OP_READ, 999, (unsigned long)buf, 4, 0, 20);
	s->flags = IOSQE_IO_LINK;
	s = prep(IORING_OP_NOP, 0, 0, 0, 0, 21);
	s->flags = IOSQE_IO_LINK;
	prep(IORING_OP_NOP, 0, 0, 0, 0, 22);
	prep(IORING_OP_NOP, 0, 0, 0, 0, 23);
	CHECK(enter(r.fd, 4, 4, IORING_ENTER_GETEVENTS) == 4);
	CHECK(ready() == 4);
	/* In any order (Linux posts the cancellations last). */
	int res[4] = {-999, -999, -999, -999};
	for (int i = 0; i < 4; i++) {
		unsigned head = U32(r.cq, r.p.cq_off.head);
		struct io_uring_cqe *c = (struct io_uring_cqe *)(r.cq + r.p.cq_off.cqes) +
					 (head & U32(r.cq, r.p.cq_off.ring_mask));
		if (c->user_data >= 20 && c->user_data < 24)
			res[c->user_data - 20] = c->res;
		__atomic_store_n((unsigned *)(r.cq + r.p.cq_off.head), head + 1, __ATOMIC_RELEASE);
	}
	CHECK(res[0] == -EBADF);
	CHECK(res[1] == -ECANCELED && res[2] == -ECANCELED);
	CHECK(res[3] == 0);
	/* Successes that ask not to be reported. */
	s = prep(IORING_OP_NOP, 0, 0, 0, 0, 24);
	s->flags = IOSQE_CQE_SKIP_SUCCESS;
	prep(IORING_OP_NOP, 0, 0, 0, 0, 25);
	CHECK(enter(r.fd, 2, 1, IORING_ENTER_GETEVENTS) == 2);
	CHECK(ready() == 1 && reap(25) == 0);
	/* The descriptor: readable while completions wait. */
	struct pollfd pf = {r.fd, POLLIN, 0};
	CHECK(poll(&pf, 1, 0) == 0);
	prep(IORING_OP_NOP, 0, 0, 0, 0, 26);
	CHECK(enter(r.fd, 1, 0, 0) == 1);
	CHECK(poll(&pf, 1, 0) == 1 && (pf.revents & POLLIN));
	CHECK(reap(26) == 0);
	char link[64], l[64];
	snprintf(link, sizeof link, "/proc/self/fd/%d", r.fd);
	ssize_t n = readlink(link, l, sizeof l - 1);
	l[n > 0 ? n : 0] = 0;
	CHECK(strcmp(l, "anon_inode:[io_uring]") == 0);
}

static void probe(void)
{
	size_t len = sizeof(struct io_uring_probe) + 256 * sizeof(struct io_uring_probe_op);
	struct io_uring_probe *pr = calloc(1, len);
	CHECK(syscall(SYS_io_uring_register, r.fd, IORING_REGISTER_PROBE, pr, 256) == 0);
	CHECK(pr->last_op >= IORING_OP_LINKAT && pr->ops_len == pr->last_op + 1);
	CHECK(pr->ops[IORING_OP_NOP].flags & IO_URING_OP_SUPPORTED);
	CHECK(pr->ops[IORING_OP_READ].flags & IO_URING_OP_SUPPORTED);
	CHECK(pr->ops[IORING_OP_OPENAT].op == IORING_OP_OPENAT);
	memset(pr, 0, len);
	pr->ops_len = 1;
	CHECK(syscall(SYS_io_uring_register, r.fd, IORING_REGISTER_PROBE, pr, 256) == -1 &&
	      errno == EINVAL);
	free(pr);
}

int main(void)
{
	setvbuf(stdout, NULL, _IOLBF, 0);
	if (!mkdtemp(dir))
		return 2;
	snprintf(path, sizeof path, "%s/f", dir);
	snprintf(path2, sizeof path2, "%s/g", dir);
	snprintf(sub, sizeof sub, "%s/d", dir);
	printf("# setup\n");
	sizes();
	printf("# file operations\n");
	files();
	printf("# chains, skipped completions, the descriptor\n");
	chains();
	printf("# probe\n");
	probe();
	rmdir(dir);
	printf("%s\n", failures ? "FAILED" : "PASSED");
	return failures ? 1 : 0;
}
