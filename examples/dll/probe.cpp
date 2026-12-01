#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <cstdint>
#include <cstddef>

struct ProbeBlock {
    std::uint32_t version, size, operation, requested_pid;
    std::uint64_t address;
    std::int32_t expected, replacement;
    std::uint32_t executed_pid;
    std::int32_t before, after;
    std::uint32_t status;
    char log[128];
};
static_assert(sizeof(ProbeBlock) == 176 && offsetof(ProbeBlock, address) == 16 && offsetof(ProbeBlock, log) == 48);
static void log(ProbeBlock* b, const char* text) noexcept {
    std::size_t i=0;
    for (; text[i] && i<sizeof(b->log)-1; ++i) b->log[i]=text[i];
    b->log[i]=0;
}
extern "C" __declspec(dllexport) DWORD WINAPI ce_probe_main(void* opaque) noexcept {
    auto* b=static_cast<ProbeBlock*>(opaque);
    if (!b || b->version!=1 || b->size!=sizeof(ProbeBlock)) return 1;
    b->executed_pid=GetCurrentProcessId();
    b->status=1;
    if (b->requested_pid!=b->executed_pid) { log(b,"PID mismatch"); return 1; }
    if (b->operation==1) Sleep(60000); // Explicit timeout scenario only.
    if (b->operation==2) ExitProcess(90); // Owned fixture exit scenario only.
    if (b->operation>2) { log(b,"unknown operation"); return 1; }
    // No exceptions cross the export. SEH covers invalid fixture addresses.
    __try {
        auto* value=reinterpret_cast<volatile std::int32_t*>(b->address);
        b->before=*value;
        if (b->before!=b->expected) { log(b,"unexpected fixture value"); return 1; }
        *value=b->replacement;
        b->after=*value;
        b->status=0;
        log(b,"probe read/write completed inside fixture");
        return 0;
    } __except(EXCEPTION_EXECUTE_HANDLER) {
        b->status=2; log(b,"fixture access failed"); return 2;
    }
}
BOOL WINAPI DllMain(HINSTANCE, DWORD, LPVOID) { return TRUE; }
