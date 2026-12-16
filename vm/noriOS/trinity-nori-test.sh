#!/bin/sh
# Test copy only: how long Nori's own threads wait for a processor, alone and beside busy
# background programs, with Foundation watching (shadow) and acting (on).
say() { echo "$@"; }
mode() { echo "mode $1" > /dev/trinity; sleep 3; }
measure() { say "TRIAL $1 $(/usr/local/bin/trinity-nori measure 15)"; }

say "== Nori OS: Linux $(uname -r), $(nproc) processors =="
lsmod | grep -q trinity_foundation && say TRINITY-NORIOS-MODULE-LOADED || say TRINITY-NORIOS-MODULE-MISSING
systemctl is-active trinity-nori.service | sed 's/^/trinity-nori.service: /'
say "Nori's processes: $(ps -u nori -o comm= | sort | uniq -c | tr -s ' ' | tr '\n' ';')"

mode shadow
measure alone
HOGS=""
for i in $(seq 1 $(( $(nproc) * 3 ))); do sh -c 'while :; do :; done' & HOGS="$HOGS $!"; done
sleep 3
measure shadow
mode on
measure on
mode shadow
measure shadow2
mode on
measure on2
say "busy programs' nice values while Foundation acts: $(ps -o ni= -p $(echo $HOGS | tr ' ' ',') | sort | uniq -c | tr -s ' ' | tr '\n' ';')"
say "Nori's nice values at the same moment: $(ps -u nori -o ni= | sort | uniq -c | tr -s ' ' | tr '\n' ';')"
say "cgroups: busy programs in $(sed -n 's/^0:://p' /proc/$(echo $HOGS | cut -d ' ' -f 1)/cgroup) (cpu.weight $(cat /sys/fs/cgroup/system.slice/trinity-test.service/cpu.weight)); Nori in $(ps -u nori -o pid= | while read p; do sed -n 's/^0:://p' /proc/$p/cgroup; done | sort -u | tr '\n' ' ')"
say "cpu controller on: root=[$(cat /sys/fs/cgroup/cgroup.subtree_control)] system.slice=[$(cat /sys/fs/cgroup/system.slice/cgroup.subtree_control)]"
mode shadow
kill $HOGS
wait 2>/dev/null

say "== Foundation's state, read from the kernel =="
cat /dev/trinity
say "== kernel log =="
dmesg | grep -i "trinity" | grep -v -E "(held back|released|would hold back|would release) sh " | tail -15
say "== Intelligence's own log =="
journalctl -u trinity-nori.service -o cat --no-pager | tail -12
say "cpu.weight after the trial: $(cat /sys/fs/cgroup/system.slice/trinity-test.service/cpu.weight)"
say "held/released lines for the busy programs: $(dmesg | grep -c -E 'trinity foundation: (held back|released) sh ')"
sleep 6
say TRINITY-NORIOS-DONE
