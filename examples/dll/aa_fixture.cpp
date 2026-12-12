#define WIN32_LEAN_AND_MEAN
#include <windows.h>

// Controlled exports for GitHub-hosted tests and the owned fixture examples.
extern "C" {
__declspec(dllexport) volatile LONG AaStopA = 0;
__declspec(dllexport) volatile LONG AaStopB = 0;
__declspec(dllexport) volatile LONG AaStarted = 0;
__declspec(dllexport) volatile LONG AaValue = 0;
__declspec(dllexport) volatile LONG AaObserved = 0;
__declspec(dllexport) DWORD WINAPI AaIncrement(void* argument) noexcept {
    if (argument) return 1;
    InterlockedIncrement(&AaValue);
    return 42;
}
__declspec(dllexport) DWORD WINAPI AaWorkerA(void* argument) noexcept {
    if (argument) return 1;
    InterlockedOr(&AaStarted, 1);
    while (!InterlockedCompareExchange(&AaStopA, 0, 0)) Sleep(5);
    return 17;
}
__declspec(dllexport) DWORD WINAPI AaWorkerB(void* argument) noexcept {
    if (argument) return 1;
    InterlockedOr(&AaStarted, 2);
    while (!InterlockedCompareExchange(&AaStopB, 0, 0)) Sleep(5);
    return 18;
}
__declspec(dllexport) DWORD WINAPI AaBarrier(void* argument) noexcept {
    if (argument) return 1;
    InterlockedExchange(&AaObserved, InterlockedCompareExchange(&AaValue, 0, 0));
    Sleep(100);
    return 43;
}
__declspec(dllexport) DWORD WINAPI AaExit(void*) noexcept {
    ExitProcess(91);
}
}
BOOL WINAPI DllMain(HINSTANCE, DWORD reason, LPVOID) {
#ifdef AA_LOAD_DELAY
    if (reason == DLL_PROCESS_ATTACH) Sleep(AA_LOAD_DELAY);
#else
    (void)reason;
#endif
    return TRUE;
}
