/*
 * Intelligence, the program-side part of UniMemory Trinity, as run in the VM.
 *
 * It knows what the programs are for: one has a frame deadline, the others
 * are background work. It tells Foundation, the kernel part, through
 * /dev/trinity, and measures what the program with the deadline gets:
 *   alone   the deadline program by itself
 *   shadow  with background work; Foundation decides and logs only
 *   on      with background work; Foundation acts
 */
#define _GNU_SOURCE
#include <fcntl.h>
#include <signal.h>
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#define FRAME_NS 16666667LL
#define WORK_NS 10000000LL
#define MAX_HOGS 32

static long long now_ns(void)
{
	struct timespec t;

	clock_gettime(CLOCK_MONOTONIC, &t);
	return t.tv_sec * 1000000000LL + t.tv_nsec;
}

static volatile unsigned long long sink;

static void spin(unsigned long long rounds)
{
	unsigned long long x = sink + 1;

	while (rounds--)
		x = x * 6364136223846793005ULL + 1442695040888963407ULL;
	sink = x;
}

static void tell(const char *fmt, ...)
{
	char line[128];
	va_list args;
	int fd = open("/dev/trinity", O_WRONLY), n;

	va_start(args, fmt);
	n = vsnprintf(line, sizeof(line), fmt, args);
	va_end(args);
	if (fd < 0 || write(fd, line, n) != n)
		perror("/dev/trinity");
	if (fd >= 0)
		close(fd);
}

static void show_foundation(void)
{
	char text[8192];
	int fd = open("/dev/trinity", O_RDONLY);
	ssize_t n;

	if (fd < 0)
		return;
	while ((n = read(fd, text, sizeof(text))) > 0)
		fwrite(text, 1, n, stdout);
	close(fd);
}

static int by_value(const void *a, const void *b)
{
	double d = *(const double *)a - *(const double *)b;

	return (d > 0) - (d < 0);
}

/* The program with a deadline: a fixed piece of work every 16.7 ms. */
static void game(int seconds, unsigned long long rounds, int out)
{
	int frames = seconds * 60, i, late = 0;
	double *ms = malloc(sizeof(double) * frames);
	long long next = now_ns() + FRAME_NS;
	char line[160];

	for (i = 0; i < frames; i++) {
		struct timespec until = { next / 1000000000LL, next % 1000000000LL };

		clock_nanosleep(CLOCK_MONOTONIC, TIMER_ABSTIME, &until, NULL);
		spin(rounds);
		ms[i] = (now_ns() - next) / 1e6;
		if (ms[i] > FRAME_NS / 1e6)
			late++;
		/* A frame that overran starts the next one at once, not in the past. */
		next += FRAME_NS;
		if (next < now_ns())
			next = now_ns();
	}
	qsort(ms, frames, sizeof(double), by_value);
	i = snprintf(line, sizeof(line), "%d %d %.2f %.2f %.2f\n", frames, late, ms[frames / 2], ms[frames * 99 / 100], ms[frames - 1]);
	if (write(out, line, i) != i)
		_exit(1);
	_exit(0);
}

static void phase(const char *name, const char *mode, int hogs, int seconds, unsigned long long rounds)
{
	pid_t hog[MAX_HOGS], player;
	int fds[2], i, frames = 0, late = 0;
	double median = 0, p99 = 0, worst = 0;
	char line[160] = "";

	if (pipe(fds))
		exit(1);
	tell("mode %s\n", mode);
	player = fork();
	if (player == 0) {
		close(fds[0]);
		game(seconds, rounds, fds[1]);
	}
	close(fds[1]);
	tell("deadline %d\n", player);
	for (i = 0; i < hogs; i++) {
		hog[i] = fork();
		if (hog[i] == 0)
			for (;;)
				spin(1000000);
		tell("background %d\n", hog[i]);
	}
	if (read(fds[0], line, sizeof(line) - 1) > 0)
		sscanf(line, "%d %d %lf %lf %lf", &frames, &late, &median, &p99, &worst);
	close(fds[0]);
	waitpid(player, NULL, 0);
	/* Before the background work ends, so what Foundation did is on record. */
	tell("clear\n");
	for (i = 0; i < hogs; i++) {
		kill(hog[i], SIGKILL);
		waitpid(hog[i], NULL, 0);
	}
	printf("TRIAL %-7s background=%-2d frames=%d late=%d median_ms=%.2f p99_ms=%.2f worst_ms=%.2f\n", name, hogs, frames, late, median, p99, worst);
	fflush(stdout);
}

int main(int argc, char **argv)
{
	int seconds = argc > 1 ? atoi(argv[1]) : 8;
	int cpus = sysconf(_SC_NPROCESSORS_ONLN);
	int hogs = cpus * 3 > MAX_HOGS ? MAX_HOGS : cpus * 3;
	unsigned long long rounds = 2000000, took;
	long long t;

	/* How many rounds are 10 ms of work on this machine. */
	spin(rounds);
	t = now_ns();
	spin(rounds * 10);
	took = now_ns() - t;
	rounds = rounds * 10 * WORK_NS / (took ? took : 1);

	printf("== Trinity Intelligence (programs) ==\n");
	printf("  %d processors; the deadline program works 10 ms of every 16.7 ms; %d background programs\n", cpus, hogs);
	fflush(stdout);
	tell("hello trinity-intelligence\n");

	phase("alone", "shadow", 0, seconds, rounds);
	phase("shadow", "shadow", hogs, seconds, rounds);
	phase("on", "on", hogs, seconds, rounds);
	phase("shadow2", "shadow", hogs, seconds, rounds);
	phase("on2", "on", hogs, seconds, rounds);

	printf("== Foundation's state, read from the kernel ==\n");
	show_foundation();
	fflush(stdout);
	return 0;
}
