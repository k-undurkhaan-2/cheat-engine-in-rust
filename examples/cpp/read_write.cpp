#include "cer.hpp"
int run(const CeApiV1& api) {
    const auto address=cer::resolve(api,"fixture_value");
    const auto value=cer::read<std::int32_t>(api,address);
    cer::write(api,address,value+1);
    cer::log(api,"Updated fixture_value");
    return 0;
}
CER_ENTRY(run)
