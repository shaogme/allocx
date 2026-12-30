/* Target libc and UAPI headers, not a syscall implementation. */
#define _GNU_SOURCE
#include <pthread.h>
#include <linux/perf_event.h>
#include <sys/ioctl.h>
#include <stddef.h>
#include <time.h>
#include <stdint.h>
#include <linux/futex.h>
#include <sys/syscall.h>

#if !defined(__linux__) || !defined(__GLIBC__) || defined(__ANDROID__) || !defined(__LP64__)
#error "This fixture requires 64-bit Linux GNU (glibc), not Bionic or musl"
#endif
_Static_assert(__BYTE_ORDER__ == __ORDER_LITTLE_ENDIAN__, "little-endian ABI");
_Static_assert(sizeof(void *) == 8 && sizeof(uint32_t) == 4, "pointer and waiting word widths");
_Static_assert(__builtin_types_compatible_p(pthread_key_t, uint32_t), "Linux GNU pthread key");
_Static_assert(__builtin_types_compatible_p(__typeof__(&pthread_key_create),
                                           int (*)(pthread_key_t *, void (*)(void *))),
               "pthread create ABI");
_Static_assert(__builtin_types_compatible_p(__typeof__(&pthread_getspecific),
                                           void *(*)(pthread_key_t)),
               "pthread get ABI");
_Static_assert(__builtin_types_compatible_p(__typeof__(&pthread_setspecific),
                                           int (*)(pthread_key_t, const void *)),
               "pthread set ABI");
_Static_assert(FUTEX_WAIT_PRIVATE == 128 && FUTEX_WAKE_PRIVATE == 129, "private futex ops");

_Static_assert(sizeof(long) == 8 && sizeof(struct timespec) == 16 &&
               offsetof(struct timespec, tv_nsec) == 8 && CLOCK_THREAD_CPUTIME_ID == 3,
               "LP64 thread CPU clock ABI");

#if defined(ALLOCX_ABI_AARCH64) && defined(__aarch64__)
_Static_assert(SYS_futex == 98 && SYS_exit_group == 94 && SYS_mbind == 235 && SYS_move_pages == 239, "Linux AArch64 syscall numbers");
#elif defined(ALLOCX_ABI_X86_64) && defined(__x86_64__)
_Static_assert(SYS_futex == 202 && SYS_exit_group == 231 && SYS_mbind == 237 && SYS_move_pages == 279, "Linux x86_64 syscall numbers");
_Static_assert(SYS_perf_event_open == 298 && PERF_ATTR_SIZE_VER0 == 64 &&
               PERF_FLAG_FD_CLOEXEC == 8 && PERF_EVENT_IOC_ENABLE == 0x2400 &&
               PERF_EVENT_IOC_DISABLE == 0x2401, "x86_64 PMU operations");
_Static_assert(PERF_FORMAT_TOTAL_TIME_ENABLED == 1 && PERF_FORMAT_TOTAL_TIME_RUNNING == 2 &&
               offsetof(struct perf_event_attr, config) == 8 &&
               offsetof(struct perf_event_attr, read_format) == 32, "PMU read and attribute layouts");
#else
#error "compiler target differs from requested Linux ABI"
#endif
