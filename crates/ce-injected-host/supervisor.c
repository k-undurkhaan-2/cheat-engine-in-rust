#define WIN32_LEAN_AND_MEAN
#include <windows.h>

// The remote bootstrap thread uses only Win32 here. Rust runs on a separate
// thread, whose TLS destructors finish before we release the module reference.
__declspec(noreturn) void cer_supervise(void* block, LPTHREAD_START_ROUTINE service) {
    HMODULE module = NULL;
    DWORD status = 1;
    if (!GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS |
            GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            (LPCWSTR)&cer_supervise, &module)) {
        VirtualFree(block, 0, MEM_RELEASE);
        ExitThread(status);
    }
    HANDLE worker = CreateThread(NULL, 0, service, block, 0, NULL);
    if (worker) {
        if (WaitForSingleObject(worker, INFINITE) == WAIT_OBJECT_0)
            GetExitCodeThread(worker, &status);
        CloseHandle(worker);
    } else {
        VirtualFree(block, 0, MEM_RELEASE);
    }
    FreeLibraryAndExitThread(module, status);
}
