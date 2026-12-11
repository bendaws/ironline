// Samples every process an app is responsible for (macOS), the way Activity
// Monitor groups them: the app itself plus its helpers and the WebKit /
// Chromium processes it spawned (those are XPC services whose parent is
// launchd, so the parent pid alone would miss them).
//
//   sampler <app pid> <interval ms>
//
// Prints one JSON line per sample to stdout until the app exits:
//   {"t":<ms since start>,"windows":<on-screen windows>,"procs":[
//     {"pid":..,"name":"..","fp":<phys_footprint bytes>,"cpu":<cpu ns>,"wk":<wakeups>}]}
//
// phys_footprint is the "Memory" column of Activity Monitor. CPU time and
// wakeups are cumulative; compare.mjs turns them into rates.
#include <CoreGraphics/CoreGraphics.h>
#include <libproc.h>
#include <mach/mach_time.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/resource.h>
#include <time.h>
#include <unistd.h>

extern int responsibility_get_pid_responsible_for_pid(pid_t);

static int on_screen_windows(pid_t owner) {
    CFArrayRef list = CGWindowListCopyWindowInfo(kCGWindowListOptionOnScreenOnly, kCGNullWindowID);
    if (!list) return 0;
    int n = 0;
    for (CFIndex i = 0; i < CFArrayGetCount(list); i++) {
        CFDictionaryRef w = CFArrayGetValueAtIndex(list, i);
        int pid = 0, layer = -1;
        CFNumberRef v = CFDictionaryGetValue(w, kCGWindowOwnerPID);
        if (v) CFNumberGetValue(v, kCFNumberIntType, &pid);
        v = CFDictionaryGetValue(w, kCGWindowLayer);
        if (v) CFNumberGetValue(v, kCFNumberIntType, &layer);
        if (pid == owner && layer == 0) n++;
    }
    CFRelease(list);
    return n;
}

static void json_str(const char *s) {
    putchar('"');
    for (; *s; s++) {
        if (*s == '"' || *s == '\\') putchar('\\');
        if ((unsigned char)*s >= 0x20) putchar(*s);
    }
    putchar('"');
}

int main(int argc, char **argv) {
    if (argc < 3) {
        fprintf(stderr, "usage: sampler <pid> <interval ms>\n");
        return 2;
    }
    pid_t target = (pid_t)atoi(argv[1]);
    int interval = atoi(argv[2]);
    mach_timebase_info_data_t tb;
    mach_timebase_info(&tb);
    struct timespec t0;
    clock_gettime(CLOCK_MONOTONIC, &t0);
    static pid_t pids[16384];
    setvbuf(stdout, NULL, _IOLBF, 0);
    while (kill(target, 0) == 0) {
        struct timespec now;
        clock_gettime(CLOCK_MONOTONIC, &now);
        long ms = (now.tv_sec - t0.tv_sec) * 1000 + (now.tv_nsec - t0.tv_nsec) / 1000000;
        int n = proc_listallpids(pids, sizeof pids) ;
        printf("{\"t\":%ld,\"windows\":%d,\"procs\":[", ms, on_screen_windows(target));
        int first = 1;
        for (int i = 0; i < n; i++) {
            pid_t p = pids[i];
            if (p != target && responsibility_get_pid_responsible_for_pid(p) != target) continue;
            struct rusage_info_v4 ri;
            if (proc_pid_rusage(p, RUSAGE_INFO_V4, (rusage_info_t *)&ri) != 0) continue;
            char name[2 * MAXCOMLEN + 1] = {0};
            proc_name(p, name, sizeof name);
            unsigned long long cpu = (ri.ri_user_time + ri.ri_system_time) * tb.numer / tb.denom;
            printf("%s{\"pid\":%d,\"name\":", first ? "" : ",", p);
            json_str(name);
            printf(",\"fp\":%llu,\"cpu\":%llu,\"wk\":%llu}", ri.ri_phys_footprint, cpu,
                   ri.ri_pkg_idle_wkups + ri.ri_interrupt_wkups);
            first = 0;
        }
        printf("]}\n");
        usleep(interval * 1000);
    }
    return 0;
}
