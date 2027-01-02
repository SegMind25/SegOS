/* A thread that always sleeps right after it woke another leaves its CPU to
 * that one. When for once it does not, the other must run soon all the same. */
#include <pthread.h>
#include <stdio.h>
#include <time.h>
#include <unistd.h>

static int to_them[2], to_us[2];
static volatile long came;

static long now(void)
{
	struct timespec t;
	clock_gettime(CLOCK_MONOTONIC, &t);
	return t.tv_sec * 1000000000L + t.tv_nsec;
}

static void *answers(void *arg)
{
	char c;
	while (read(to_them[0], &c, 1) == 1) {
		came = now();
		if (write(to_us[1], &c, 1) != 1)
			break;
	}
	return arg;
}

int main(void)
{
	pthread_t t;
	char c = 0;
	long rounds = 0, late = 0;

	if (pipe(to_them) || pipe(to_us) || pthread_create(&t, NULL, answers, NULL))
		return 1;
	for (int k = 0; k < 10; k++) {
		for (int i = 0; i < 200; i++)
			rounds += write(to_them[1], &c, 1) == 1 && read(to_us[0], &c, 1) == 1;
		came = 0;
		long start = now();
		if (write(to_them[1], &c, 1) != 1)
			return 1;
		while (now() - start < 200000000L)
			; /* busy, and calls nothing */
		late += came == 0 || came - start > 100000000L;
		rounds += read(to_us[0], &c, 1) == 1;
	}
	printf("%s rounds == 2010\n", rounds == 2010 ? "ok  " : "FAIL");
	printf("%s late == 0\n", late == 0 ? "ok  " : "FAIL");
	close(to_them[1]);
	pthread_join(t, NULL);
	return 0;
}
