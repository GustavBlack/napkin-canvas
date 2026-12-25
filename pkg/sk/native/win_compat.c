// Windows: the POSIX names this program asks for, answered from the Win32 API.
// Compiled only for the Windows target; on macOS and Linux the file is empty.
#ifdef _WIN32
#define WIN32_LEAN_AND_MEAN
#include <stdlib.h>
#include <windows.h>

// The two sysconf names this program asks for: 85 is _SC_PHYS_PAGES and 30 is
// _SC_PAGESIZE on Linux, which is what the caller in pkg/sk/system.blood means.
// Blood reads the answer as i64, so the return is long long: C's long is 32-bit here.
long long sysconf(int name) {
    SYSTEM_INFO info;
    GetSystemInfo(&info);
    if (name == 30) return (long long)info.dwPageSize;
    if (name == 85) {
        MEMORYSTATUSEX mem;
        mem.dwLength = sizeof mem;
        if (!GlobalMemoryStatusEx(&mem)) return -1;
        return (long long)(mem.ullTotalPhys / info.dwPageSize);
    }
    return -1;
}

// POSIX realpath: the absolute, normalized form of path. Blood passes the buffer's
// length as a third argument, which POSIX realpath does not take and this one does.
// NULL when the path does not fit, as realpath answers.
char *realpath(const char *path, char *resolved, unsigned long long room) {
    return _fullpath(resolved, path, room);
}
#endif
