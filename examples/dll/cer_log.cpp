#include "../../sdk/cer.hpp"
int run(const CeApiV3& api) {
    cer::log(api.base.base,"precompiled CER startup");
    return 0;
}
CER_ENTRY_V3(run)
