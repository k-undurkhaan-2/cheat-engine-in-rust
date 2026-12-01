#include "../../sdk/cer.hpp"
#ifndef CER_TEST_ABI
#define CER_TEST_ABI 3
#endif
[[maybe_unused]] static int check(const CeApiV1& api) {
    const auto address=cer::resolve(api,"fixture_value");
    const auto before=cer::read<std::int32_t>(api,address);
    cer::write<std::int32_t>(api,address,before+1);
    cer::log(api,"precompiled CER ABI "+std::to_string(api.abi_version)+", target width "+std::to_string(api.pointer_width));
    return 0;
}
#if CER_TEST_ABI == 1
int run(const CeApiV1& api) { return check(api); }
CER_ENTRY(run)
#elif CER_TEST_ABI == 2
int run(const CeApiV2& api) { return check(api.base); }
CER_ENTRY_V2(run)
#elif CER_TEST_ABI == 3
int run(const CeApiV3& api) { return check(api.base.base); }
CER_ENTRY_V3(run)
#else
extern "C" __declspec(dllexport) std::uint32_t ce_script_abi_version() noexcept { return CER_TEST_ABI; }
extern "C" __declspec(dllexport) int ce_script_main(const CeApiV1*) noexcept { return 9; }
#endif
