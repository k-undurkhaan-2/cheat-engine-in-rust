#include "cer.hpp"
#include <sstream>

int run(const CeApiV2& api) {
    const auto base = cer::resolve(api.base, "fixture_value");
    std::ostringstream request;
    request << R"({"output":"snapshots/cpp-pool.cersnap","mode":"exact-pool","sampling":"rediscover","source":{"kind":"scan","value_type":"i32","query":{"mode":"exact","value":"123456"},"options":{"start":"0x)"
            << std::hex << base << R"(","end":"0x)" << base + 4
            << R"("}},"frames":3,"interval_ms":100})";
    const auto result = cer::capture_snapshot(api, request.str());
    cer::log(api.base, "Captured frames: " + std::to_string(result.frames_written));
    return result.complete ? 0 : 1;
}
CER_ENTRY_V2(run)
