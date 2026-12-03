#include "../../sdk/cer.hpp"

// Register fixture_region_start/end before invoking this read-only V3 example.
static int run(const CeApiV3& api) {
    const auto& base = api.base.base;
    const auto start = cer::resolve(base, "fixture_region_start");
    const auto end = cer::resolve(base, "fixture_region_end");
    cer::log(base, cer::query_regions(api, {{start, end}, {start, end}}));
    return 0;
}
CER_ENTRY_V3(run)
