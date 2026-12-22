/*
 * Phase 6 conformance test: IPv6 sockets over the loopback interface, and
 * what they have to do with IPv4's. `cargo xtask test` runs it on Linux and
 * on SegOS; both must print exactly inet6.expected.
 */
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <errno.h>
#include <netinet/in.h>
#include <netinet/tcp.h>
#include <stdio.h>
#include <string.h>
#include <sys/socket.h>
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

#define SA(a) (struct sockaddr *)&(a), sizeof(a)

static struct sockaddr_in6 v6(const char *ip, int port)
{
	struct sockaddr_in6 a;
	memset(&a, 0, sizeof a);
	a.sin6_family = AF_INET6;
	a.sin6_port = htons(port);
	inet_pton(AF_INET6, ip, &a.sin6_addr);
	return a;
}

static struct sockaddr_in v4(const char *ip, int port)
{
	struct sockaddr_in a;
	memset(&a, 0, sizeof a);
	a.sin_family = AF_INET;
	a.sin_port = htons(port);
	inet_pton(AF_INET, ip, &a.sin_addr);
	return a;
}

/* Whether a sockaddr is an IPv6 one of `ip`. */
static int is(const struct sockaddr_in6 *a, socklen_t len, const char *ip)
{
	struct in6_addr want;
	inet_pton(AF_INET6, ip, &want);
	return len == sizeof *a && a->sin6_family == AF_INET6 &&
	       !memcmp(&a->sin6_addr, &want, sizeof want);
}

static int at(int fd, int peer, const char *ip)
{
	struct sockaddr_in6 a;
	socklen_t len = sizeof a;
	if ((peer ? getpeername : getsockname)(fd, (struct sockaddr *)&a, &len))
		return 0;
	return is(&a, len, ip);
}

static int port_of(int fd)
{
	struct sockaddr_in6 a;
	socklen_t len = sizeof a;
	if (getsockname(fd, (struct sockaddr *)&a, &len) < 0)
		return -1;
	return ntohs(a.sin6_port);
}

static int only(int fd, int v)
{
	return setsockopt(fd, IPPROTO_IPV6, IPV6_V6ONLY, &v, sizeof v);
}

static int get_only(int fd)
{
	int v = -1;
	socklen_t len = sizeof v;
	return getsockopt(fd, IPPROTO_IPV6, IPV6_V6ONLY, &v, &len) ? -1 : v;
}

static void tcp(void)
{
	char buf[64];
	struct sockaddr_in6 a = v6("::1", 0);

	printf("# TCP over ::1\n");
	int l = socket(AF_INET6, SOCK_STREAM, 0);
	CHECK(l >= 0);
	CHECK(bind(l, SA(a)) == 0);
	CHECK(at(l, 0, "::1"));
	CHECK(listen(l, 4) == 0);
	a = v6("::1", port_of(l));
	int c = socket(AF_INET6, SOCK_STREAM, 0);
	CHECK(connect(c, SA(a)) == 0);
	CHECK(at(c, 0, "::1") && at(c, 1, "::1"));
	struct sockaddr_in6 peer;
	socklen_t len = sizeof peer;
	int s = accept(l, (struct sockaddr *)&peer, &len);
	CHECK(s >= 0);
	CHECK(is(&peer, len, "::1") && ntohs(peer.sin6_port) == port_of(c));
	CHECK(write(c, "hello", 5) == 5);
	CHECK(read(s, buf, sizeof buf) == 5 && !memcmp(buf, "hello", 5));
	CHECK(write(s, "back", 4) == 4);
	CHECK(read(c, buf, sizeof buf) == 4 && !memcmp(buf, "back", 4));
	close(s);
	CHECK(read(c, buf, sizeof buf) == 0);
	close(c);
	close(l);
	c = socket(AF_INET6, SOCK_STREAM, 0);
	CHECK(connect(c, SA(a)) == -1 && errno == ECONNREFUSED);
	close(c);

	printf("# IPv4 clients of a socket on ::\n");
	l = socket(AF_INET6, SOCK_STREAM, 0);
	a = v6("::", 0);
	CHECK(get_only(l) == 0);
	CHECK(bind(l, SA(a)) == 0);
	CHECK(at(l, 0, "::"));
	CHECK(only(l, 1) == -1 && errno == EINVAL);
	CHECK(listen(l, 4) == 0);
	int port = port_of(l);
	struct sockaddr_in b = v4("127.0.0.1", port);
	c = socket(AF_INET, SOCK_STREAM, 0);
	CHECK(connect(c, SA(b)) == 0);
	len = sizeof peer;
	s = accept(l, (struct sockaddr *)&peer, &len);
	CHECK(s >= 0 && is(&peer, len, "::ffff:127.0.0.1"));
	CHECK(at(s, 0, "::ffff:127.0.0.1"));
	CHECK(write(c, "four", 4) == 4);
	CHECK(read(s, buf, sizeof buf) == 4 && !memcmp(buf, "four", 4));
	close(c);
	close(s);
	a = v6("::ffff:127.0.0.1", port);
	c = socket(AF_INET6, SOCK_STREAM, 0);
	CHECK(connect(c, SA(a)) == 0);
	CHECK(at(c, 0, "::ffff:127.0.0.1") && at(c, 1, "::ffff:127.0.0.1"));
	close(c);
	int f = socket(AF_INET, SOCK_STREAM, 0);
	b = v4("0.0.0.0", port);
	CHECK(bind(f, SA(b)) == -1 && errno == EADDRINUSE);
	close(l);

	printf("# IPV6_V6ONLY\n");
	l = socket(AF_INET6, SOCK_STREAM, 0);
	CHECK(only(l, 1) == 0);
	CHECK(get_only(l) == 1);
	a = v6("::ffff:127.0.0.1", 0);
	CHECK(bind(l, SA(a)) == -1 && errno == EINVAL);
	CHECK(connect(l, SA(a)) == -1 && errno == ENETUNREACH);
	a = v6("::", 0);
	CHECK(bind(l, SA(a)) == 0);
	CHECK(listen(l, 4) == 0);
	b = v4("127.0.0.1", port_of(l));
	c = socket(AF_INET, SOCK_STREAM, 0);
	CHECK(connect(c, SA(b)) == -1 && errno == ECONNREFUSED);
	close(c);
	/* Each family has the port for itself. */
	CHECK(bind(f, SA(b)) == 0);
	CHECK(listen(f, 4) == 0);
	c = socket(AF_INET, SOCK_STREAM, 0);
	CHECK(connect(c, SA(b)) == 0);
	close(c);
	close(f);
	close(l);
}

static void udp(void)
{
	static char big[65528], got[65528];
	char buf[64];
	struct sockaddr_in6 from;
	socklen_t len = sizeof from;

	printf("# UDP over ::1\n");
	int r = socket(AF_INET6, SOCK_DGRAM, 0);
	struct sockaddr_in6 a = v6("::", 0);
	CHECK(bind(r, SA(a)) == 0);
	a = v6("::1", port_of(r));
	int s = socket(AF_INET6, SOCK_DGRAM, 0);
	CHECK(sendto(s, "ping", 4, 0, SA(a)) == 4);
	CHECK(recvfrom(r, buf, sizeof buf, 0, (struct sockaddr *)&from, &len) == 4);
	CHECK(is(&from, len, "::1") && ntohs(from.sin6_port) == port_of(s));
	CHECK(connect(s, SA(a)) == 0);
	CHECK(at(s, 0, "::1") && at(s, 1, "::1"));
	for (unsigned i = 0; i < sizeof big; i++)
		big[i] = i * 7 + i / 256;
	CHECK(send(s, big, 65000, 0) == 65000);
	CHECK(recv(r, got, sizeof got, 0) == 65000 && !memcmp(big, got, 65000));
	CHECK(send(s, big, 65528, 0) == -1 && errno == EMSGSIZE);

	printf("# UDP from and to IPv4\n");
	int f = socket(AF_INET, SOCK_DGRAM, 0);
	struct sockaddr_in b = v4("127.0.0.1", port_of(r));
	CHECK(sendto(f, "four", 4, 0, SA(b)) == 4);
	len = sizeof from;
	CHECK(recvfrom(r, buf, sizeof buf, 0, (struct sockaddr *)&from, &len) == 4);
	CHECK(is(&from, len, "::ffff:127.0.0.1"));
	CHECK(sendto(r, "answer", 6, 0, SA(from)) == 6);
	CHECK(recv(f, buf, sizeof buf, 0) == 6 && !memcmp(buf, "answer", 6));
	close(f);
	close(s);
	close(r);
}

static void addresses(void)
{
	printf("# addresses\n");
	int s = socket(AF_INET6, SOCK_STREAM, 0);
	struct sockaddr_in6 a = v6("2001:db8::1", 0);
	CHECK(bind(s, SA(a)) == -1 && errno == EADDRNOTAVAIL);
	/* Of which interface? */
	a = v6("fe80::1", 0);
	CHECK(bind(s, SA(a)) == -1 && errno == EINVAL);
	a = v6("fe80::1", 9);
	CHECK(connect(s, SA(a)) == -1 && errno == EINVAL);
	a = v6("::1", 0);
	CHECK(bind(s, (struct sockaddr *)&a, 16) == -1 && errno == EINVAL);
	a.sin6_family = AF_UNIX;
	CHECK(bind(s, SA(a)) == -1 && errno == EAFNOSUPPORT);
	close(s);

	char line[128], name[32];
	unsigned index, prefix, scope, flags;
	int found = 0;
	FILE *f = fopen("/proc/net/if_inet6", "r");
	CHECK(f != NULL);
	while (f && fscanf(f, "%64s %x %x %x %x %31s", line, &index, &prefix,
			   &scope, &flags, name) == 6)
		if (!strcmp(line, "00000000000000000000000000000001"))
			found = prefix == 128 && scope == 0x10 &&
				flags == 0x80 && !strcmp(name, "lo");
	CHECK(found);
}

int main(void)
{
	alarm(60);
	tcp();
	udp();
	addresses();
	printf("%s\n", failures ? "FAILED" : "PASSED");
	return failures != 0;
}
