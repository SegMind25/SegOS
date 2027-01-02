/* Four threads write to the same new pages at the same moment. Each page is
 * made once, empty, and no thread's byte is lost. */
#define _GNU_SOURCE
#include <pthread.h>
#include <stdio.h>
#include <string.h>
#include <sys/mman.h>

enum { THREADS = 4, PAGES = 2000, ROUNDS = 5 };
static unsigned char *mem;
static pthread_barrier_t start;

static void *writes(void *arg)
{
	long me = (long)arg;
	for (int r = 0; r < ROUNDS; r++) {
		pthread_barrier_wait(&start);
		for (long p = 0; p < PAGES; p++)
			mem[p * 4096 + me] = me + 1;
		pthread_barrier_wait(&start);
		pthread_barrier_wait(&start);
	}
	return arg;
}

int main(void)
{
	pthread_t t[THREADS];
	long lost = 0, dirty = 0;

	pthread_barrier_init(&start, NULL, THREADS + 1);
	for (long i = 0; i < THREADS; i++)
		pthread_create(&t[i], NULL, writes, (void *)i);
	for (int r = 0; r < ROUNDS; r++) {
		mem = mmap(NULL, PAGES * 4096, PROT_READ | PROT_WRITE,
			   MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
		if (mem == MAP_FAILED)
			return 1;
		pthread_barrier_wait(&start);
		pthread_barrier_wait(&start);
		for (long p = 0; p < PAGES; p++)
			for (int i = 0; i < 4096; i++) {
				if (i < THREADS)
					lost += mem[p * 4096 + i] != i + 1;
				else
					dirty += mem[p * 4096 + i] != 0;
			}
		memset(mem, 0xff, PAGES * 4096);
		munmap(mem, PAGES * 4096);
		pthread_barrier_wait(&start);
	}
	for (int i = 0; i < THREADS; i++)
		pthread_join(t[i], NULL);
	printf("%s lost == 0\n", lost == 0 ? "ok  " : "FAIL");
	printf("%s dirty == 0\n", dirty == 0 ? "ok  " : "FAIL");
	return 0;
}
