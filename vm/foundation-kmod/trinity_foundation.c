// SPDX-License-Identifier: GPL-2.0
/*
 * Foundation, the kernel part of UniMemory Trinity.
 *
 * It runs inside the kernel. At load it reads what Genesis, the firmware
 * part, left for this boot. It then samples the processors and memory at the
 * rate Genesis chose, takes the intent of the running programs from
 * Intelligence through /dev/trinity, and while the program with a deadline is
 * short of something it holds the background programs back. What it saw is
 * written to the firmware's store for Genesis to read on the next boot.
 *
 * Modes: off (observe only), shadow (decide and log), on (act).
 */
#include <linux/module.h>
#include <linux/miscdevice.h>
#include <linux/fs.h>
#include <linux/uaccess.h>
#include <linux/efi.h>
#include <linux/workqueue.h>
#include <linux/mm.h>
#include <linux/sched.h>
#include <linux/sched/task.h>
#include <linux/pid.h>
#include <linux/tick.h>
#include <linux/kernel_stat.h>
#include <linux/mutex.h>
#include <linux/slab.h>
#include <linux/string.h>
#include <linux/ktime.h>
#include <linux/cpumask.h>

#define TRINITY_VENDOR EFI_GUID(0x7c1e5a2f, 0x93b4, 0x4d11, 0xa0, 0xc6, 0x54, 0x52, 0x4e, 0x49, 0x54, 0x59)
#define MAX_BACKGROUND 16
#define MAX_NORI 64
#define LOG_LINES 24
#define LOG_WIDTH 120
#define HELD_NICE 15
#define BUSY_SHORT 85
#define CALM_MS 2000

enum { MODE_OFF, MODE_SHADOW, MODE_ON };
static const char *const mode_names[] = { "off", "shadow", "on" };

struct background {
	pid_t pid;
	bool held;
	bool applied;
	int nice_before;
};

static DEFINE_MUTEX(lock);
static struct delayed_work sampler;
static efi_guid_t vendor = TRINITY_VENDOR;
static efi_char16_t genesis_name[] = L"TrinityGenesis";
static efi_char16_t report_name[] = L"TrinityFoundation";

static char genesis[2048];
static bool genesis_seen;
static unsigned int boot_number;
static unsigned int sample_ms = 100;

static int mode = MODE_SHADOW;
static char client[32];
static bool intelligence_seen;
static pid_t deadline_pid;
/* Nori's own processes, as Intelligence last listed them. Never held back. */
static pid_t nori[MAX_NORI];
static unsigned int nori_count;
static bool nori_seen;
static struct background background[MAX_BACKGROUND];

static bool is_nori(pid_t pid)
{
	unsigned int i;

	for (i = 0; i < nori_count; i++)
		if (nori[i] == pid)
			return true;
	return false;
}

/* Someone is waiting on the processors: Nori, or a test program with a deadline. */
static bool has_deadline(void)
{
	return deadline_pid || nori_count;
}

static const char *protected_name(char *buf, size_t size)
{
	if (nori_count)
		scnprintf(buf, size, "Nori (%u processes)", nori_count);
	else
		scnprintf(buf, size, "%d", deadline_pid);
	return buf;
}

/* Lowers or restores every thread of a background process, not only its first. */
static void set_process_nice(struct task_struct *leader, int nice)
{
	struct task_struct *t;

	rcu_read_lock();
	for_each_thread(leader, t)
		set_user_nice(t, nice);
	rcu_read_unlock();
}

static u64 started_ns, last_wall_ns, last_idle_ns, last_report_ns;
static unsigned int busy_now, busy_peak;
static unsigned long available_mb, total_mb, min_available_mb = ULONG_MAX;
static u64 samples, tight_samples, holds, releases;
static unsigned int calm_ms;
static bool report_written;

static char log_lines[LOG_LINES][LOG_WIDTH];
static unsigned int log_next;

static void decided(const char *fmt, ...)
{
	char *line = log_lines[log_next++ % LOG_LINES];
	va_list args;
	int n = scnprintf(line, LOG_WIDTH, "[%6llu ms] ", div_u64(ktime_get_ns() - started_ns, NSEC_PER_MSEC));

	va_start(args, fmt);
	vscnprintf(line + n, LOG_WIDTH - n, fmt, args);
	va_end(args);
	pr_info("trinity foundation: %s\n", line + n);
}

static u64 genesis_number(const char *key, u64 otherwise)
{
	size_t len = strlen(key);
	const char *p = genesis;
	u64 v;

	while (p && *p) {
		if (!strncmp(p, key, len) && p[len] == '=' && sscanf(p + len + 1, "%llu", &v) == 1)
			return v;
		p = strchr(p, '\n');
		if (p)
			p++;
	}
	return otherwise;
}

static void read_genesis(void)
{
	unsigned long size = sizeof(genesis) - 1;
	efi_status_t status;
	u32 attributes;

	if (!efivar_is_available()) {
		pr_warn("trinity foundation: this kernel has no access to firmware variables\n");
		return;
	}
	if (efivar_lock())
		return;
	status = efivar_get_variable(genesis_name, &vendor, &attributes, &size, genesis);
	efivar_unlock();
	if (status != EFI_SUCCESS) {
		pr_warn("trinity foundation: nothing from Genesis this boot (status %#lx)\n", status);
		genesis[0] = 0;
		return;
	}
	genesis[size] = 0;
	genesis_seen = true;
	boot_number = genesis_number("boot", 0);
	sample_ms = clamp_t(u64, genesis_number("sample_ms", 100), 10, 1000);
}

/* What this boot looked like, for Genesis to read on the next one. */
static void write_report(void)
{
	char *text = kmalloc(512, GFP_KERNEL);
	efi_status_t status;
	int n;

	if (!text)
		return;
	n = scnprintf(text, 512,
		      "trinity=1\nboot=%u\nsamples=%llu\ntight_samples=%llu\nholds=%llu\nbusy_peak=%u\nmem_min_available_mb=%lu\nintelligence_seen=%d\nnori_seen=%d\nmode=%s\nuptime_ms=%llu\n",
		      boot_number, samples, tight_samples, holds, busy_peak, min_available_mb == ULONG_MAX ? 0 : min_available_mb, intelligence_seen, nori_seen,
		      mode_names[mode], div_u64(ktime_get_ns() - started_ns, NSEC_PER_MSEC));
	if (efivar_is_available() && efivar_supports_writes()) {
		status = efivar_set_variable(report_name, &vendor,
					     EFI_VARIABLE_NON_VOLATILE | EFI_VARIABLE_BOOTSERVICE_ACCESS | EFI_VARIABLE_RUNTIME_ACCESS, n, text);
		report_written = status == EFI_SUCCESS;
		if (!report_written)
			pr_warn("trinity foundation: could not write the report for Genesis (status %#lx)\n", status);
	}
	kfree(text);
}

static u64 idle_ns(void)
{
	u64 total = 0;
	int cpu;

	for_each_online_cpu(cpu) {
		u64 us = get_cpu_idle_time_us(cpu, NULL);
		struct kernel_cpustat stat;

		if (us != -1ULL) {
			total += us * NSEC_PER_USEC;
		} else {
			kcpustat_cpu_fetch(&stat, cpu);
			total += stat.cpustat[CPUTIME_IDLE];
		}
	}
	return total;
}

static struct task_struct *task_of(pid_t nr)
{
	struct pid *pid = find_get_pid(nr);
	struct task_struct *task = pid ? get_pid_task(pid, PIDTYPE_PID) : NULL;

	put_pid(pid);
	return task;
}

static void hold(struct background *b, const char *why)
{
	struct task_struct *task = task_of(b->pid);
	char who[32];

	if (!task || is_nori(b->pid)) {
		if (task)
			put_task_struct(task);
		b->pid = 0;
		return;
	}
	b->held = true;
	b->applied = false;
	holds++;
	if (mode == MODE_ON) {
		b->nice_before = task_nice(task);
		set_process_nice(task, HELD_NICE);
		b->applied = true;
	}
	decided("%s %s (%d) for %s: %s", b->applied ? "held back" : "would hold back", task->comm, b->pid, protected_name(who, sizeof(who)), why);
	put_task_struct(task);
}

static void release(struct background *b, const char *why)
{
	struct task_struct *task;

	if (!b->held)
		return;
	task = task_of(b->pid);
	if (task) {
		if (b->applied)
			set_process_nice(task, b->nice_before);
		decided("%s %s (%d): %s", b->applied ? "released" : "would release", task->comm, b->pid, why);
		put_task_struct(task);
	}
	b->held = false;
	b->applied = false;
	releases++;
}

static void release_all(const char *why)
{
	int i;

	for (i = 0; i < MAX_BACKGROUND; i++)
		release(&background[i], why);
}

static void sample(struct work_struct *work)
{
	u64 now = ktime_get_ns(), idle = idle_ns();
	u64 wall = (now - last_wall_ns) * num_online_cpus();
	struct sysinfo info;
	bool mem_tight, short_of;
	char why[64];
	int i;

	mutex_lock(&lock);
	busy_now = wall ? 100 - min_t(u64, 100, div64_u64((idle - last_idle_ns) * 100, wall)) : 0;
	last_wall_ns = now;
	last_idle_ns = idle;
	si_meminfo(&info);
	total_mb = info.totalram >> (20 - PAGE_SHIFT);
	available_mb = si_mem_available() >> (20 - PAGE_SHIFT);
	samples++;
	busy_peak = max(busy_peak, busy_now);
	min_available_mb = min(min_available_mb, available_mb);

	mem_tight = available_mb * 10 < total_mb;
	short_of = busy_now >= BUSY_SHORT || mem_tight;
	if (short_of)
		tight_samples++;

	if (mode != MODE_OFF && has_deadline() && short_of) {
		calm_ms = 0;
		if (mem_tight)
			scnprintf(why, sizeof(why), "%lu MB of memory left", available_mb);
		else
			scnprintf(why, sizeof(why), "the processors are %u%% busy", busy_now);
		for (i = 0; i < MAX_BACKGROUND; i++)
			if (background[i].pid && !background[i].held)
				hold(&background[i], why);
	} else {
		calm_ms += sample_ms;
		if (calm_ms >= CALM_MS || !has_deadline() || mode == MODE_OFF)
			release_all(has_deadline() ? "nothing is short any more" : "no program has a deadline");
	}
	mutex_unlock(&lock);

	if (now - last_report_ns > 5 * NSEC_PER_SEC) {
		last_report_ns = now;
		write_report();
	}
	schedule_delayed_work(&sampler, msecs_to_jiffies(sample_ms));
}

/* "nori 12 34 ...": the whole current list of Nori's processes. */
static void set_nori(char *list)
{
	unsigned int before = nori_count, i;
	char *word;
	int pid;

	nori_count = 0;
	while ((word = strsep(&list, " ")) != NULL)
		if (*word && !kstrtoint(word, 10, &pid) && pid > 1 && nori_count < MAX_NORI)
			nori[nori_count++] = pid;
	/* A process that has become Nori's is never held back. */
	for (i = 0; i < MAX_BACKGROUND; i++)
		if (background[i].pid && is_nori(background[i].pid)) {
			release(&background[i], "it is one of Nori's processes");
			background[i].pid = 0;
		}
	if (!nori_seen || (before == 0) != (nori_count == 0))
		decided(nori_count ? "Nori is running: %u processes" : "Nori has no processes running (%u)", nori_count);
	nori_seen = true;
}

/* "background-set 56 78 ...": the whole current list; anything not on it is released. */
static void set_background(char *list)
{
	pid_t wanted[MAX_BACKGROUND];
	unsigned int count = 0, i, j;
	char *word;
	int pid;

	while ((word = strsep(&list, " ")) != NULL)
		if (*word && !kstrtoint(word, 10, &pid) && pid > 1 && !is_nori(pid) && pid != deadline_pid && count < MAX_BACKGROUND)
			wanted[count++] = pid;
	for (i = 0; i < MAX_BACKGROUND; i++) {
		bool keep = false;

		for (j = 0; j < count && background[i].pid; j++)
			keep |= wanted[j] == background[i].pid;
		if (background[i].pid && !keep) {
			release(&background[i], "it is no longer busy");
			background[i].pid = 0;
		}
	}
	for (j = 0; j < count; j++) {
		bool have = false;

		for (i = 0; i < MAX_BACKGROUND; i++)
			have |= background[i].pid == wanted[j];
		for (i = 0; i < MAX_BACKGROUND && !have; i++)
			if (!background[i].pid) {
				background[i] = (struct background){ .pid = wanted[j] };
				have = true;
			}
	}
}

/* One line from Intelligence. */
static void command(char *line)
{
	int pid, i;

	if (!strncmp(line, "nori", 4) && (line[4] == ' ' || !line[4])) {
		set_nori(line + 4);
	} else if (!strncmp(line, "background-set", 14) && (line[14] == ' ' || !line[14])) {
		set_background(line + 14);
	} else if (!strncmp(line, "hello ", 6)) {
		strscpy(client, strim(line + 6), sizeof(client));
		intelligence_seen = true;
		decided("Intelligence connected: %s", client);
	} else if (sscanf(line, "deadline %d", &pid) == 1) {
		deadline_pid = pid;
		decided("program %d has the deadline", pid);
	} else if (sscanf(line, "background %d", &pid) == 1) {
		if (is_nori(pid))
			return;
		for (i = 0; i < MAX_BACKGROUND; i++) {
			if (background[i].pid == pid)
				return;
		}
		for (i = 0; i < MAX_BACKGROUND; i++) {
			if (!background[i].pid) {
				background[i] = (struct background){ .pid = pid };
				return;
			}
		}
	} else if (!strncmp(line, "clear", 5)) {
		release_all("Intelligence withdrew its intent");
		deadline_pid = 0;
		memset(background, 0, sizeof(background));
	} else if (!strncmp(line, "mode ", 5)) {
		for (i = 0; i < ARRAY_SIZE(mode_names); i++) {
			if (!strcmp(strim(line + 5), mode_names[i]) && mode != i) {
				release_all("the mode is changing");
				mode = i;
				decided("mode %s", mode_names[i]);
			}
		}
	}
}

static ssize_t trinity_write(struct file *file, const char __user *from, size_t count, loff_t *pos)
{
	char *text, *rest, *line;

	if (count >= 2048)
		return -E2BIG;
	text = memdup_user_nul(from, count);
	if (IS_ERR(text))
		return PTR_ERR(text);
	rest = text;
	mutex_lock(&lock);
	while ((line = strsep(&rest, "\n")) != NULL)
		if (*line)
			command(line);
	mutex_unlock(&lock);
	kfree(text);
	return count;
}

/* The state is put together when the device is opened and read from there. */
static int trinity_open(struct inode *inode, struct file *file)
{
	const size_t size = 8192;
	char *text = kmalloc(size, GFP_KERNEL);
	int n, i;

	if (!text)
		return -ENOMEM;
	mutex_lock(&lock);
	n = scnprintf(text, size, "[foundation]\nmode=%s\ngenesis_seen=%d\nboot=%u\nsample_ms=%u\nsamples=%llu\ntight_samples=%llu\n", mode_names[mode], genesis_seen,
		      boot_number, sample_ms, samples, tight_samples);
	n += scnprintf(text + n, size - n, "busy_percent=%u\nbusy_peak=%u\nmem_available_mb=%lu\nmem_total_mb=%lu\nholds=%llu\nreleases=%llu\nreport_written=%d\n", busy_now,
		       busy_peak, available_mb, total_mb, holds, releases, report_written);
	n += scnprintf(text + n, size - n, "[intelligence]\nconnected=%d\nname=%s\ndeadline_pid=%d\nnori=", intelligence_seen, client, deadline_pid);
	for (i = 0; i < nori_count; i++)
		n += scnprintf(text + n, size - n, "%d ", nori[i]);
	n += scnprintf(text + n, size - n, "\nbackground=");
	for (i = 0; i < MAX_BACKGROUND; i++)
		if (background[i].pid)
			n += scnprintf(text + n, size - n, "%d%s ", background[i].pid, background[i].applied ? "(held)" : background[i].held ? "(would hold)" : "");
	n += scnprintf(text + n, size - n, "\n[genesis]\n%s[decisions]\n", genesis);
	for (i = 0; i < LOG_LINES; i++) {
		const char *line = log_lines[(log_next + i) % LOG_LINES];

		if (*line)
			n += scnprintf(text + n, size - n, "%s\n", line);
	}
	mutex_unlock(&lock);
	file->private_data = text;
	return 0;
}

static ssize_t trinity_read(struct file *file, char __user *to, size_t count, loff_t *pos)
{
	const char *text = file->private_data;

	return simple_read_from_buffer(to, count, pos, text, strlen(text));
}

static int trinity_close(struct inode *inode, struct file *file)
{
	kfree(file->private_data);
	return 0;
}

static const struct file_operations trinity_ops = {
	.owner = THIS_MODULE,
	.open = trinity_open,
	.read = trinity_read,
	.write = trinity_write,
	.release = trinity_close,
	.llseek = default_llseek,
};

static struct miscdevice trinity_device = {
	.minor = MISC_DYNAMIC_MINOR,
	.name = "trinity",
	.fops = &trinity_ops,
	.mode = 0600,
};

static int __init trinity_init(void)
{
	int err;

	started_ns = last_wall_ns = last_report_ns = ktime_get_ns();
	last_idle_ns = idle_ns();
	read_genesis();
	err = misc_register(&trinity_device);
	if (err)
		return err;
	if (genesis_seen)
		decided("Genesis handed over boot %u; sampling every %u ms", boot_number, sample_ms);
	else
		decided("nothing from Genesis; sampling every %u ms", sample_ms);
	INIT_DELAYED_WORK(&sampler, sample);
	schedule_delayed_work(&sampler, msecs_to_jiffies(sample_ms));
	return 0;
}

static void __exit trinity_exit(void)
{
	cancel_delayed_work_sync(&sampler);
	misc_deregister(&trinity_device);
	mutex_lock(&lock);
	release_all("Foundation is unloading");
	mutex_unlock(&lock);
	write_report();
	pr_info("trinity foundation: unloaded; report for Genesis %s\n", report_written ? "written" : "not written");
}

module_init(trinity_init);
module_exit(trinity_exit);
MODULE_LICENSE("GPL");
MODULE_DESCRIPTION("UniMemory Trinity: Foundation, the kernel part");
MODULE_IMPORT_NS(EFIVAR);
