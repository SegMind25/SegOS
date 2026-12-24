// The vector registers stay a thread's own: other programs, signal
// handlers and forks do not disturb them. With AVX where the processor has
// it, else with SSE: the output is the same.
#define _GNU_SOURCE
#include <cpuid.h>
#include <pthread.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/auxv.h>
#include <sys/wait.h>
#include <ucontext.h>
#include <unistd.h>

typedef struct {
	uint8_t b[16][32];
} regs;

static int avx;

#define EACH(X) X(0) X(1) X(2) X(3) X(4) X(5) X(6) X(7) X(8) X(9) X(10) X(11) X(12) X(13) X(14) X(15)
#define ALL "xmm0", "xmm1", "xmm2", "xmm3", "xmm4", "xmm5", "xmm6", "xmm7", "xmm8", "xmm9", "xmm10", \
	"xmm11", "xmm12", "xmm13", "xmm14", "xmm15"
#define LOAD(n) "vmovdqu " #n "*32(%0), %%ymm" #n "\n"
#define STORE(n) "vmovdqu %%ymm" #n ", " #n "*32(%1)\n"
#define LOAD_SSE(n) "movdqu " #n "*32(%0), %%xmm" #n "\n"
#define STORE_SSE(n) "movdqu %%xmm" #n ", " #n "*32(%1)\n"

// Fills the registers from `in`, does system call `nr` with two arguments
// (or none, and spins), and reads them into `out`.
static long across(const regs *in, regs *out, long nr, long a, long b, long spins)
{
	long r = nr;
	if (avx)
		__asm__ volatile(EACH(LOAD)
			"test %%rax, %%rax\njs 1f\nsyscall\n"
			"1: dec %%rdx\njg 1b\n" EACH(STORE)
			: : "r"(in), "r"(out), "a"(nr), "D"(a), "S"(b), "d"(spins)
			: "rcx", "r11", "memory", "cc", ALL);
	else
		__asm__ volatile(EACH(LOAD_SSE)
			"test %%rax, %%rax\njs 1f\nsyscall\n"
			"1: dec %%rdx\njg 1b\n" EACH(STORE_SSE)
			: : "r"(in), "r"(out), "a"(nr), "D"(a), "S"(b), "d"(spins)
			: "rcx", "r11", "memory", "cc", ALL);
	return r;
}

static void fill(regs *r, int seed)
{
	for (int i = 0; i < 16; i++)
		for (int k = 0; k < 32; k++)
			r->b[i][k] = seed * 31 + i * 32 + k;
}

static int same(const regs *a, const regs *b)
{
	for (int i = 0; i < 16; i++)
		if (memcmp(a->b[i], b->b[i], avx ? 32 : 16))
			return 0;
	return 1;
}

static void *others(void *arg)
{
	regs in, out;
	long ok = 1;
	fill(&in, (int)(long)arg);
	for (int i = 0; i < 40; i++) {
		across(&in, &out, 24 /* sched_yield */, 0, 0, 1 << 16);
		ok &= same(&in, &out);
	}
	return (void *)ok;
}

static volatile int marked;

static void handler(int sig, siginfo_t *info, void *context)
{
	(void)sig;
	(void)info;
	ucontext_t *u = context;
	uint8_t *fp = (uint8_t *)u->uc_mcontext.fpregs;
	uint32_t magic, size, end;
	memcpy(&magic, fp + 464, 4);
	memcpy(&size, fp + 464 + 16, 4);
	// With AVX the frame says that there is more, and where it ends.
	if (avx) {
		memcpy(&end, fp + size, 4);
		marked = magic == 0x46505853 && end == 0x46505845 && (uintptr_t)fp % 64 == 0;
	} else {
		marked = (uintptr_t)fp % 16 == 0;
	}
	regs mine, out;
	fill(&mine, 99);
	across(&mine, &out, -1, 0, 0, 1);
}

int main(void)
{
	unsigned a, b, c, d;
	avx = __get_cpuid(1, &a, &b, &c, &d) && (c & bit_OSXSAVE) && (c & bit_AVX);
	if (avx) {
		__asm__("xgetbv" : "=a"(a), "=d"(d) : "c"(0));
		avx = (a & 6) == 6;
	}

	pthread_t t[8];
	for (long i = 0; i < 8; i++)
		pthread_create(&t[i], NULL, others, (void *)(i + 1));
	long ok = 1;
	for (int i = 0; i < 8; i++) {
		void *r;
		pthread_join(t[i], &r);
		ok &= (long)r;
	}
	printf("eight threads, each its own: %s\n", ok ? "yes" : "no");

	struct sigaction act = {.sa_sigaction = handler, .sa_flags = SA_SIGINFO};
	sigaction(SIGUSR1, &act, NULL);
	regs in, out;
	fill(&in, 7);
	across(&in, &out, 62 /* kill */, getpid(), SIGUSR1, 1);
	printf("kept across a signal's handler: %s\n", same(&in, &out) ? "yes" : "no");
	printf("the frame is as Linux makes it: %s\n", marked ? "yes" : "no");

	fflush(stdout);
	fill(&in, 12);
	int parent = getpid();
	across(&in, &out, 57 /* fork */, 0, 0, 1);
	if (getpid() != parent)
		_exit(same(&in, &out) ? 0 : 1);
	int status;
	wait(&status);
	printf("a child starts with its parent's: %s\n", status == 0 ? "yes" : "no");
	printf("and the parent keeps them: %s\n", same(&in, &out) ? "yes" : "no");

	// A handler's least stack has room for all of it.
	unsigned long least = getauxval(51 /* AT_MINSIGSTKSZ */);
	printf("room for a handler is known: %s\n", least > 512 + 400 && least < 16384 ? "yes" : "no");
	return 0;
}
