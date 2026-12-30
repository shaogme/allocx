/* Windows GNU (MinGW-w64) SDK header checks. No Win32 API is executed. */
#ifndef _WIN32_WINNT
#define _WIN32_WINNT 0x0602
#endif
#include <windows.h>
#include <fibersapi.h>
#include <memoryapi.h>
#include <stddef.h>
#include <synchapi.h>
#include <sysinfoapi.h>

#if !defined(__MINGW64__) || !defined(_WIN64) || !defined(__x86_64__)
#error "compiler target must be x86_64 Windows GNU"
#endif
_Static_assert(_WIN32_WINNT >= 0x0602, "Windows 8 minimum for address waiting");
_Static_assert(sizeof(DWORD) == 4 && sizeof(BOOL) == 4, "DWORD and BOOL widths");
_Static_assert(sizeof(void *) == 8 && sizeof(SIZE_T) == 8, "pointer and byte count widths");
_Static_assert(__builtin_types_compatible_p(PFLS_CALLBACK_FUNCTION, VOID (WINAPI *)(PVOID)),
               "FLS callback ABI");
_Static_assert(__builtin_types_compatible_p(__typeof__(&FlsAlloc),
                                           DWORD (WINAPI *)(PFLS_CALLBACK_FUNCTION)),
               "FLS key allocation ABI");
_Static_assert(__builtin_types_compatible_p(__typeof__(&FlsGetValue), PVOID (WINAPI *)(DWORD)),
               "FLS get ABI");
_Static_assert(__builtin_types_compatible_p(__typeof__(&FlsSetValue), BOOL (WINAPI *)(DWORD, PVOID)),
               "FLS set ABI");
_Static_assert(__builtin_types_compatible_p(__typeof__(&WaitOnAddress),
                                           BOOL (WINAPI *)(volatile VOID *, PVOID, SIZE_T, DWORD)),
               "WaitOnAddress ABI");
_Static_assert(__builtin_types_compatible_p(__typeof__(&WakeByAddressSingle), VOID (WINAPI *)(PVOID)),
               "WakeByAddressSingle has no result");
_Static_assert(__builtin_types_compatible_p(__typeof__(&GetLastError), DWORD (WINAPI *)(void)),
               "GetLastError ABI");
_Static_assert(__builtin_types_compatible_p(__typeof__(&SetLastError), VOID (WINAPI *)(DWORD)),
               "SetLastError ABI");
_Static_assert(FAST_FAIL_FATAL_APP_EXIT == 7, "fast-fail reason");

_Static_assert(sizeof(SYSTEM_INFO) == 48 && _Alignof(SYSTEM_INFO) == 8, "SYSTEM_INFO layout");
_Static_assert(offsetof(SYSTEM_INFO, dwOemId) == 0 && sizeof(((SYSTEM_INFO *)0)->dwOemId) == 4,
               "processor information union");
_Static_assert(offsetof(SYSTEM_INFO, dwPageSize) == 4, "page size");
_Static_assert(offsetof(SYSTEM_INFO, lpMinimumApplicationAddress) == 8, "minimum address");
_Static_assert(offsetof(SYSTEM_INFO, lpMaximumApplicationAddress) == 16, "maximum address");
_Static_assert(offsetof(SYSTEM_INFO, dwActiveProcessorMask) == 24, "CPU mask");
_Static_assert(offsetof(SYSTEM_INFO, dwNumberOfProcessors) == 32, "processor count");
_Static_assert(offsetof(SYSTEM_INFO, dwProcessorType) == 36, "processor type");
_Static_assert(offsetof(SYSTEM_INFO, dwAllocationGranularity) == 40, "allocation granularity");
_Static_assert(offsetof(SYSTEM_INFO, wProcessorLevel) == 44, "processor level");
_Static_assert(offsetof(SYSTEM_INFO, wProcessorRevision) == 46, "processor revision");
_Static_assert(__builtin_types_compatible_p(__typeof__(&GetSystemInfo), VOID (WINAPI *)(LPSYSTEM_INFO)),
               "GetSystemInfo ABI");
_Static_assert(__builtin_types_compatible_p(__typeof__(&VirtualAlloc),
                                           LPVOID (WINAPI *)(LPVOID, SIZE_T, DWORD, DWORD)),
               "VirtualAlloc ABI");
_Static_assert(__builtin_types_compatible_p(__typeof__(&VirtualFree), BOOL (WINAPI *)(LPVOID, SIZE_T, DWORD)),
               "VirtualFree ABI");
_Static_assert(MEM_RESERVE == 0x2000 && MEM_COMMIT == 0x1000 &&
               MEM_DECOMMIT == 0x4000 && MEM_RELEASE == 0x8000, "virtual memory operations");
_Static_assert(PAGE_NOACCESS == 1 && PAGE_READWRITE == 4, "page protection");
