#!/bin/bash
# Which kernel interfaces the Foundation module may use in the VM's kernel.
H=/usr/src/linux-headers-6.8.0-149
grep -n "efivar_get_variable\|efivar_set_variable\|efivar_lock\|efivar_unlock\|efivar_is_available\|efivar_supports_writes" $H/include/linux/efi.h
grep -E "	(efivar_get_variable|efivar_set_variable|efivar_lock|efivar_unlock|efivar_is_available|efivar_supports_writes|set_user_nice|get_cpu_idle_time_us|si_mem_available|si_meminfo|get_avenrun|find_get_pid|find_vpid|pid_task|get_pid_task|kernel_cpustat|kcpustat_cpu_fetch|nr_running|sched_setattr_nocheck|psi_memstall_enter|register_oom_notifier|ktime_get_coarse_real_ts64)	" $H-generic/Module.symvers | awk '{print $2, $4, $5}'
