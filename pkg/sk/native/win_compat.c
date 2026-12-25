// Windows: the POSIX names this program asks for, answered from the Win32 API.
// Compiled only for the Windows target; on macOS and Linux the file is empty.
#ifdef _WIN32
#define WIN32_LEAN_AND_MEAN
#include <stdlib.h>
#include <string.h>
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

// POSIX realpath: the canonical on-disk path of an existing file or directory, resolving
// junctions, symlinks and exact casing. Blood passes the buffer's length as a third argument.
// Returns NULL when the path does not exist, cannot be decoded as UTF-8, or does not fit.
char *realpath(const char *path, char *resolved, unsigned long long room) {
    if (!path || !*path || !resolved || room == 0) return NULL;
    int wlen = MultiByteToWideChar(CP_UTF8, MB_ERR_INVALID_CHARS, path, -1, NULL, 0);
    if (wlen <= 0) return NULL;
    wchar_t *wpath = (wchar_t *)malloc((size_t)wlen * sizeof(wchar_t));
    if (!wpath) return NULL;
    if (MultiByteToWideChar(CP_UTF8, MB_ERR_INVALID_CHARS, path, -1, wpath, wlen) <= 0) {
        free(wpath);
        return NULL;
    }
    HANDLE h = CreateFileW(
        wpath,
        0,
        FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
        NULL,
        OPEN_EXISTING,
        FILE_FLAG_BACKUP_SEMANTICS,
        NULL
    );
    free(wpath);
    if (h == INVALID_HANDLE_VALUE) return NULL;

    DWORD needed = GetFinalPathNameByHandleW(h, NULL, 0, FILE_NAME_NORMALIZED | VOLUME_NAME_DOS);
    if (needed == 0) {
        CloseHandle(h);
        return NULL;
    }
    wchar_t *wout = (wchar_t *)malloc((size_t)(needed + 1) * sizeof(wchar_t));
    if (!wout) {
        CloseHandle(h);
        return NULL;
    }
    DWORD got = GetFinalPathNameByHandleW(h, wout, needed + 1, FILE_NAME_NORMALIZED | VOLUME_NAME_DOS);
    CloseHandle(h);
    if (got == 0 || got > needed) {
        free(wout);
        return NULL;
    }

    const wchar_t *src = wout;
    wchar_t *unc_buf = NULL;
    if (got >= 8 && wout[0] == L'\\' && wout[1] == L'\\' && wout[2] == L'?' && wout[3] == L'\\'
        && wout[4] == L'U' && wout[5] == L'N' && wout[6] == L'C' && wout[7] == L'\\') {
        size_t tail = (size_t)(got - 8);
        unc_buf = (wchar_t *)malloc((tail + 3) * sizeof(wchar_t));
        if (!unc_buf) {
            free(wout);
            return NULL;
        }
        unc_buf[0] = L'\\';
        unc_buf[1] = L'\\';
        memcpy(unc_buf + 2, wout + 8, (tail + 1) * sizeof(wchar_t));
        src = unc_buf;
    } else if (got >= 7 && wout[0] == L'\\' && wout[1] == L'\\' && wout[2] == L'?' && wout[3] == L'\\'
        && ((wout[4] >= L'A' && wout[4] <= L'Z') || (wout[4] >= L'a' && wout[4] <= L'z'))
        && wout[5] == L':' && wout[6] == L'\\') {
        src = wout + 4;
    }

    int u8len = WideCharToMultiByte(CP_UTF8, 0, src, -1, NULL, 0, NULL, NULL);
    if (u8len <= 0 || (unsigned long long)u8len > room) {
        free(unc_buf);
        free(wout);
        return NULL;
    }
    int written = WideCharToMultiByte(CP_UTF8, 0, src, -1, resolved, (int)room, NULL, NULL);
    free(unc_buf);
    free(wout);
    if (written <= 0) return NULL;
    return resolved;
}
#endif
