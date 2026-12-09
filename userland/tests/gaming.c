/*
 * Phase 9 conformance test: what games and Proton ask of the kernel.
 *
 * futex_waitv (Linux 5.16; Wine and Proton's "fsync" wait on many
 * Windows objects with it): a word that does not hold its value fails
 * the whole wait with EAGAIN, a timeout (absolute, on CLOCK_MONOTONIC)
 * gives ETIMEDOUT, a wake on any one futex ends the wait with its index,
 * and bad arguments are EINVAL.
 *
 * Scheduling classes: SCHED_IDLE and SCHED_BATCH need no privilege and
 * read back; SCHED_FIFO with a priority works (or is EPERM without
 * CAP_SYS_NICE, as in some containers) and reads back when it works.
 *
 * `cargo xtask test` runs it on Linux and SegOS; both must print exactly
 * gaming.expected and exit with 0.
 */
#define _GNU_SOURCE
#include <errno.h>
#include <pthread.h>
#include <sched.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#ifndef SYS_futex_waitv
#define SYS_futex_waitv 449
#endif
#ifndef FUTEX_WAKE_PRIVATE
#define FUTEX_WAKE_PRIVATE (1 | 128)
#endif
#ifndef FUTEX2_SIZE_U32
#define FUTEX2_SIZE_U32 0x02
#endif
#ifndef FUTEX2_PRIVATE
#define FUTEX2_PRIVATE 128
#endif

struct waitv {
	uint64_t val;
	uint64_t uaddr;
	uint32_t flags;
	uint32_t reserved;
};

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

static uint32_t a, b;

static long waitv(struct waitv *w, unsigned n, unsigned flags, struct timespec *ts)
{
	return syscall(SYS_futex_waitv, w, n, flags, ts, CLOCK_MONOTONIC);
}

static void two(struct waitv w[2], uint32_t va, uint32_t vb)
{
	memset(w, 0, 2 * sizeof *w);
	w[0] = (struct waitv){va, (uintptr_t)&a, FUTEX2_SIZE_U32 | FUTEX2_PRIVATE, 0};
	w[1] = (struct waitv){vb, (uintptr_t)&b, FUTEX2_SIZE_U32 | FUTEX2_PRIVATE, 0};
}

static struct timespec in_ms(long ms)
{
	struct timespec t;
	clock_gettime(CLOCK_MONOTONIC, &t);
	t.tv_nsec += ms * 1000000;
	t.tv_sec += t.tv_nsec / 1000000000;
	t.tv_nsec %= 1000000000;
	return t;
}

static long woken_index = -2;

static void *waiter(void *arg)
{
	(void)arg;
	struct waitv w[2];
	two(w, 0, 0);
	struct timespec t = in_ms(5000);
	woken_index = waitv(w, 2, 0, &t);
	return NULL;
}

static void futexes(void)
{
	struct waitv w[2];
	a = 0;
	b = 0;
	two(w, 1, 0);
	CHECK(waitv(w, 2, 0, NULL) == -1 && errno == EAGAIN);
	two(w, 0, 0);
	struct timespec t = in_ms(50);
	CHECK(waitv(w, 2, 0, &t) == -1 && errno == ETIMEDOUT);
	CHECK(waitv(w, 0, 0, NULL) == -1 && errno == EINVAL);
	CHECK(waitv(w, 2, 1, NULL) == -1 && errno == EINVAL);
	CHECK(waitv(w, 129, 0, NULL) == -1 && errno == EINVAL);
	w[1].flags = 3; /* 64-bit words: not supported by Linux either */
	CHECK(waitv(w, 2, 0, NULL) == -1 && errno == EINVAL);

	/* A wake on the second futex ends a wait on both with index 1. */
	pthread_t th;
	CHECK(pthread_create(&th, NULL, waiter, NULL) == 0);
	usleep(100000);
	__atomic_store_n(&b, 1, __ATOMIC_SEQ_CST);
	long n = syscall(SYS_futex, &b, FUTEX_WAKE_PRIVATE, 1, NULL, NULL, 0);
	pthread_join(th, NULL);
	CHECK(n == 1);
	CHECK(woken_index == 1);
}

/* musl's wrappers are stubs (ENOSYS): the system calls themselves. */
static int setsched(int policy, struct sched_param *p)
{
	return syscall(SYS_sched_setscheduler, 0, policy, p);
}

static int getsched(void)
{
	return syscall(SYS_sched_getscheduler, 0);
}

static int child_scheduling(void)
{
	struct sched_param p = {0};
	if (setsched(SCHED_BATCH, &p) != 0 || getsched() != SCHED_BATCH)
		return 1;
	if (setsched(SCHED_IDLE, &p) != 0 || getsched() != SCHED_IDLE)
		return 2;
	/* A priority is EINVAL for the normal classes. */
	p.sched_priority = 5;
	if (setsched(SCHED_IDLE, &p) != -1 || errno != EINVAL)
		return 3;
	return 0;
}

static void scheduling(void)
{
	pid_t pid = fork();
	if (pid == 0)
		_exit(child_scheduling());
	int status;
	CHECK(waitpid(pid, &status, 0) == pid && WIFEXITED(status) && WEXITSTATUS(status) == 0);

	pid = fork();
	if (pid == 0) {
		struct sched_param p = {.sched_priority = 10};
		int r = setsched(SCHED_FIFO, &p);
		if (r != 0)
			_exit(errno == EPERM ? 0 : 1);
		struct sched_param q = {0};
		_exit(getsched() == SCHED_FIFO && syscall(SYS_sched_getparam, 0, &q) == 0 &&
				      q.sched_priority == 10
			      ? 0
			      : 2);
	}
	CHECK(waitpid(pid, &status, 0) == pid && WIFEXITED(status) && WEXITSTATUS(status) == 0);
	CHECK(sched_get_priority_max(SCHED_FIFO) == 99);
	CHECK(sched_get_priority_min(SCHED_RR) == 1);
}

int main(void)
{
	setvbuf(stdout, NULL, _IONBF, 0);
	printf("# futex_waitv\n");
	futexes();
	printf("# scheduling classes\n");
	scheduling();
	if (failures) {
		printf("FAILED (%d)\n", failures);
		return 1;
	}
	printf("PASSED\n");
	return 0;
}
