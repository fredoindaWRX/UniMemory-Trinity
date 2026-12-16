/*
 * Intelligence for Nori OS: tells Foundation, the kernel part, which processes
 * are Nori's and which other processes are busy, once a second.
 *
 *   trinity-nori run [config]      the service (config: /etc/trinity/nori.conf)
 *   trinity-nori measure <seconds> [config]
 *                                  how much processor time Nori's threads got and
 *                                  how long they waited for one, over that window
 *
 * Config lines:
 *   user nori                      every process of this user is Nori's
 *   unit nori-kiosk@tty1.service   every process in this systemd unit is Nori's
 *   mode shadow                    Foundation's mode when the service starts
 *   busy_percent 20                a non-Nori process using this much of one
 *                                  processor is background work
 */
#define _GNU_SOURCE
#include <ctype.h>
#include <dirent.h>
#include <fcntl.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <unistd.h>

#define MAX_UNITS 8
#define MAX_PIDS 4096
#define MAX_NORI 64
#define MAX_BACKGROUND 16

static int nori_uid = -1;
static char units[MAX_UNITS][96];
static int unit_count;
static char start_mode[16] = "shadow";
static int busy_percent = 20;

static void load_config(const char *path)
{
	char line[256], key[32], val[200];
	FILE *f = fopen(path, "r");

	if (!f) {
		perror(path);
		exit(2);
	}
	while (fgets(line, sizeof(line), f)) {
		if (sscanf(line, "%31s %199s", key, val) != 2 || key[0] == '#')
			continue;
		if (!strcmp(key, "user")) {
			FILE *pw = fopen("/etc/passwd", "r");
			char entry[512];

			while (pw && fgets(entry, sizeof(entry), pw)) {
				char *name = strtok(entry, ":"), *x = strtok(NULL, ":"), *uid = strtok(NULL, ":");

				if (name && x && uid && !strcmp(name, val))
					nori_uid = atoi(uid);
			}
			if (pw)
				fclose(pw);
		} else if (!strcmp(key, "unit") && unit_count < MAX_UNITS) {
			snprintf(units[unit_count++], sizeof(units[0]), "/%s", val);
		} else if (!strcmp(key, "mode")) {
			snprintf(start_mode, sizeof(start_mode), "%s", val);
		} else if (!strcmp(key, "busy_percent")) {
			busy_percent = atoi(val);
		}
	}
	fclose(f);
}

static int read_text(const char *path, char *buf, size_t size)
{
	int fd = open(path, O_RDONLY), n;

	if (fd < 0)
		return -1;
	n = read(fd, buf, size - 1);
	close(fd);
	if (n < 0)
		return -1;
	buf[n] = 0;
	return n;
}

static int is_nori(int pid)
{
	char path[64], text[4096];
	int i;

	if (nori_uid >= 0) {
		snprintf(path, sizeof(path), "/proc/%d/status", pid);
		if (read_text(path, text, sizeof(text)) > 0) {
			char *uid = strstr(text, "\nUid:");

			if (uid && atoi(uid + 5) == nori_uid)
				return 1;
		}
	}
	snprintf(path, sizeof(path), "/proc/%d/cgroup", pid);
	if (unit_count && read_text(path, text, sizeof(text)) > 0)
		for (i = 0; i < unit_count; i++) {
			char *at = strstr(text, units[i]);

			if (at && (at[strlen(units[i])] == '\n' || at[strlen(units[i])] == '/' || !at[strlen(units[i])]))
				return 1;
		}
	return 0;
}

/*
 * How much processor time a process has WANTED so far, in ns: time running plus
 * time waiting to run, over all its threads. Measuring only what it got would
 * make a held-back program look idle and get it released at once.
 */
static long long demand_of(int pid)
{
	char path[64], text[256];
	long long total = 0;
	DIR *d;
	struct dirent *e;

	snprintf(path, sizeof(path), "/proc/%d/cmdline", pid);
	if (read_text(path, text, sizeof(text)) <= 0)
		return -1; /* kernel thread, or gone */
	snprintf(path, sizeof(path), "/proc/%d/task", pid);
	if (!(d = opendir(path)))
		return -1;
	while ((e = readdir(d))) {
		char file[300];
		unsigned long long cpu, wait;

		if (!isdigit((unsigned char)e->d_name[0]))
			continue;
		snprintf(file, sizeof(file), "/proc/%d/task/%s/schedstat", pid, e->d_name);
		if (read_text(file, text, sizeof(text)) > 0 && sscanf(text, "%llu %llu", &cpu, &wait) == 2)
			total += cpu + wait;
	}
	closedir(d);
	return total;
}

/* The cgroup a process is in ("/system.slice/x.service"), from /proc/<pid>/cgroup. */
static int cgroup_of(int pid, char *out, size_t size)
{
	char path[64], text[512], *at;

	snprintf(path, sizeof(path), "/proc/%d/cgroup", pid);
	if (read_text(path, text, sizeof(text)) <= 0 || !(at = strstr(text, "0::")))
		return -1;
	at += 3;
	at[strcspn(at, "\n")] = 0;
	snprintf(out, size, "%s", at);
	return 0;
}

/*
 * Foundation decides who is held back; it lowers their nice value, which only
 * counts against processes in the same cgroup. The kernel shares processor time
 * between sibling cgroups by their cpu.weight first, and modules cannot change
 * that, so Intelligence carries out that half of Foundation's decision: the
 * branch of the cgroup tree the held process is in, just below where it meets
 * Nori's, gets the lowest weight until Foundation releases it.
 */
#define MAX_LOWERED 32
static struct lowered {
	char path[256];
	char weight[16];
} lowered[MAX_LOWERED];
static int lowered_n;

static char nori_cgroups[MAX_NORI][256];
static int nori_cgroup_n;

static int components(const char *p)
{
	int n = 0;

	for (; *p; p++)
		n += *p == '/' && p[1];
	return n;
}

/* The first `count` components of a cgroup path. */
static void prefix(const char *path, int count, char *out, size_t size)
{
	const char *p = path;
	int seen = 0;

	if (*p == '/')
		p++;
	while (*p && !(*p == '/' && ++seen == count))
		p++;
	snprintf(out, size, "%.*s", (int)(p - path), path);
}

/* Whole components two cgroup paths have in common, from the root. */
static int common(const char *a, const char *b)
{
	int n = 0, i = 0;

	while (a[i] == '/' && b[i] == '/') {
		int j = i + 1;

		while (a[j] && a[j] != '/' && a[j] == b[j])
			j++;
		if (j == i + 1 || !((a[j] == '/' || !a[j]) && (b[j] == '/' || !b[j])))
			break;
		n++;
		i = j;
	}
	return n;
}

/* The branch to lower for a held process, or -1 if lowering it would slow Nori too. */
static int branch_for(const char *held, char *out, size_t size)
{
	int deepest = 0, i;

	for (i = 0; i < nori_cgroup_n; i++) {
		int c = common(held, nori_cgroups[i]);

		if (c > deepest)
			deepest = c;
	}
	if (deepest + 1 > components(held))
		return -1;
	prefix(held, deepest + 1, out, size);
	return 0;
}

static void restore(int i)
{
	char file[300];
	FILE *f;

	snprintf(file, sizeof(file), "/sys/fs/cgroup%s/cpu.weight", lowered[i].path);
	if ((f = fopen(file, "w"))) {
		fputs(lowered[i].weight, f);
		fclose(f);
	}
	printf("trinity-nori: restored %s to cpu.weight %s\n", lowered[i].path, lowered[i].weight);
	lowered[i] = lowered[--lowered_n];
}

static void lower(const char *path)
{
	char file[300], old[16] = "";
	FILE *f;
	int i;

	for (i = 0; i < lowered_n; i++)
		if (!strcmp(lowered[i].path, path))
			return;
	if (lowered_n == MAX_LOWERED)
		return;
	snprintf(file, sizeof(file), "/sys/fs/cgroup%s/cpu.weight", path);
	if (read_text(file, old, sizeof(old)) <= 0)
		return; /* no cpu controller on this branch */
	old[strcspn(old, "\n")] = 0;
	if (!(f = fopen(file, "w")))
		return;
	fputs("1", f);
	fclose(f);
	snprintf(lowered[lowered_n].path, sizeof(lowered[0].path), "%s", path);
	snprintf(lowered[lowered_n].weight, sizeof(lowered[0].weight), "%s", old);
	lowered_n++;
	printf("trinity-nori: lowered %s from cpu.weight %s to 1 (Foundation is holding it back)\n", path, old);
}

/* Carries out the cgroup half of what Foundation holds back right now. */
static void follow_foundation(void)
{
	char state[8192], *bg, *word, branch[256], cg[256];
	char wanted[MAX_LOWERED][256];
	int fd = open("/dev/trinity", O_RDONLY), n, wanted_n = 0, i, j;

	if (fd < 0)
		return;
	n = read(fd, state, sizeof(state) - 1);
	close(fd);
	if (n <= 0)
		return;
	state[n] = 0;
	if ((bg = strstr(state, "\nbackground="))) {
		bg += 12;
		bg[strcspn(bg, "\n")] = 0;
		while ((word = strsep(&bg, " ")))
			if (strstr(word, "(held)") && cgroup_of(atoi(word), cg, sizeof(cg)) == 0 && branch_for(cg, branch, sizeof(branch)) == 0 &&
			    wanted_n < MAX_LOWERED)
				snprintf(wanted[wanted_n++], sizeof(wanted[0]), "%s", branch);
	}
	for (i = lowered_n - 1; i >= 0; i--) {
		int keep = 0;

		for (j = 0; j < wanted_n; j++)
			keep |= !strcmp(wanted[j], lowered[i].path);
		if (!keep)
			restore(i);
	}
	for (j = 0; j < wanted_n; j++)
		lower(wanted[j]);
	fflush(stdout);
}

static void stop(int sig)
{
	(void)sig;
	while (lowered_n)
		restore(lowered_n - 1);
	fflush(stdout);
	_exit(0);
}

static int list_pids(int *pids)
{
	DIR *d = opendir("/proc");
	struct dirent *e;
	int n = 0;

	while (d && (e = readdir(d)) && n < MAX_PIDS)
		if (isdigit((unsigned char)e->d_name[0]))
			pids[n++] = atoi(e->d_name);
	if (d)
		closedir(d);
	return n;
}

static int tell(const char *text)
{
	int fd = open("/dev/trinity", O_WRONLY), ok;

	if (fd < 0)
		return -1;
	ok = write(fd, text, strlen(text)) == (ssize_t)strlen(text);
	close(fd);
	return ok ? 0 : -1;
}

#define KEEP_SECONDS 10

struct seen {
	int pid;
	long long demand; /* ns wanted so far */
	int pct;          /* of one processor, over the last second */
	time_t busy_until;
};

static int busiest_first(const void *a, const void *b)
{
	return ((const struct seen *)b)->pct - ((const struct seen *)a)->pct;
}

static int run(void)
{
	static struct seen last[MAX_PIDS], now[MAX_PIDS], busy[MAX_PIDS];
	static int pids[MAX_PIDS];
	int last_n = 0, me = getpid(), reported_nori = -1;
	char text[2048];

	signal(SIGTERM, stop);
	signal(SIGINT, stop);
	snprintf(text, sizeof(text), "hello trinity-nori\nmode %s\n", start_mode);
	while (tell(text) < 0)
		sleep(1);
	printf("trinity-nori: connected; Nori = uid %d and %d unit(s); mode %s\n", nori_uid, unit_count, start_mode);
	fflush(stdout);
	for (;;) {
		int n = list_pids(pids), now_n = 0, nori_n = 0, busy_n = 0, i, j;
		time_t t_now = time(NULL);
		size_t len = snprintf(text, sizeof(text), "nori");
		char cg[256];

		nori_cgroup_n = 0;
		for (i = 0; i < n; i++) {
			int pid = pids[i];
			long long d;

			if (pid <= 1 || pid == me)
				continue;
			if (is_nori(pid)) {
				if (nori_n++ < MAX_NORI && len < sizeof(text) - 16)
					len += snprintf(text + len, sizeof(text) - len, " %d", pid);
				if (cgroup_of(pid, cg, sizeof(cg)) == 0 && nori_cgroup_n < MAX_NORI) {
					for (j = 0; j < nori_cgroup_n && strcmp(nori_cgroups[j], cg); j++)
						;
					if (j == nori_cgroup_n)
						snprintf(nori_cgroups[nori_cgroup_n++], sizeof(nori_cgroups[0]), "%s", cg);
				}
				continue;
			}
			if ((d = demand_of(pid)) < 0)
				continue;
			now[now_n] = (struct seen){ pid, d, 0, 0 };
			for (j = 0; j < last_n; j++) {
				if (last[j].pid != pid)
					continue;
				now[now_n].pct = (int)((d - last[j].demand) / 10000000LL);
				now[now_n].busy_until = last[j].busy_until;
				break;
			}
			/* Wants enough of a processor to be background work; stays so for a while. */
			if (now[now_n].pct >= busy_percent)
				now[now_n].busy_until = t_now + KEEP_SECONDS;
			if (now[now_n].busy_until >= t_now)
				busy[busy_n++] = now[now_n];
			now_n++;
		}
		/* The hungriest first; Foundation takes at most MAX_BACKGROUND. */
		qsort(busy, busy_n, sizeof(busy[0]), busiest_first);
		len += snprintf(text + len, sizeof(text) - len, "\nbackground-set");
		for (i = 0; i < busy_n && i < MAX_BACKGROUND; i++)
			len += snprintf(text + len, sizeof(text) - len, " %d", busy[i].pid);
		snprintf(text + len, sizeof(text) - len, "\n");
		tell(text);
		follow_foundation();
		if (nori_n != reported_nori && (nori_n == 0 || reported_nori <= 0)) {
			printf("trinity-nori: Nori has %d process(es)\n", nori_n);
			fflush(stdout);
		}
		reported_nori = nori_n;
		memcpy(last, now, sizeof(now[0]) * now_n);
		last_n = now_n;
		sleep(1);
	}
}

struct thread {
	int tid;
	unsigned long long cpu, wait;
};

static int snapshot(struct thread *out, int max)
{
	static int pids[MAX_PIDS];
	int n = list_pids(pids), count = 0, i;

	for (i = 0; i < n; i++) {
		char path[64], text[128];
		DIR *d;
		struct dirent *e;

		if (pids[i] <= 1 || !is_nori(pids[i]))
			continue;
		snprintf(path, sizeof(path), "/proc/%d/task", pids[i]);
		if (!(d = opendir(path)))
			continue;
		while ((e = readdir(d)) && count < max) {
			char file[96];

			if (!isdigit((unsigned char)e->d_name[0]))
				continue;
			snprintf(file, sizeof(file), "%s/%s/schedstat", path, e->d_name);
			if (read_text(file, text, sizeof(text)) > 0 && sscanf(text, "%llu %llu", &out[count].cpu, &out[count].wait) == 2)
				out[count++].tid = atoi(e->d_name);
		}
		closedir(d);
	}
	return count;
}

static int measure(int seconds)
{
	static struct thread a[MAX_PIDS], b[MAX_PIDS];
	int an = snapshot(a, MAX_PIDS), bn, i, j;
	unsigned long long cpu = 0, wait = 0;

	sleep(seconds);
	bn = snapshot(b, MAX_PIDS);
	for (i = 0; i < bn; i++) {
		unsigned long long c0 = 0, w0 = 0;

		for (j = 0; j < an; j++)
			if (a[j].tid == b[i].tid) {
				c0 = a[j].cpu, w0 = a[j].wait;
				break;
			}
		cpu += b[i].cpu - c0;
		wait += b[i].wait - w0;
	}
	printf("nori_threads=%d nori_cpu_ms_per_s=%.1f nori_wait_ms_per_s=%.1f wait_per_cpu=%.2f\n", bn, cpu / 1e6 / seconds, wait / 1e6 / seconds,
	       cpu ? (double)wait / cpu : 0.0);
	return 0;
}

int main(int argc, char **argv)
{
	if (argc >= 2 && !strcmp(argv[1], "run")) {
		load_config(argc > 2 ? argv[2] : "/etc/trinity/nori.conf");
		return run();
	}
	if (argc >= 3 && !strcmp(argv[1], "measure")) {
		load_config(argc > 3 ? argv[3] : "/etc/trinity/nori.conf");
		return measure(atoi(argv[2]));
	}
	fprintf(stderr, "usage: trinity-nori run [config] | measure <seconds> [config]\n");
	return 2;
}
