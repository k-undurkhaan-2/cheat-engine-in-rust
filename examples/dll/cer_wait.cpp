#include "../../sdk/cer.hpp"
#define WIN32_LEAN_AND_MEAN
#include <windows.h>
int run(const CeApiV1& api) {
    cer::log(api,"waiting for cancellation");
    while (!api.should_stop(api.context)) Sleep(10);
    return 0;
}
CER_ENTRY(run)
