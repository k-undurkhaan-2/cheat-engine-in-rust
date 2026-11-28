#include "cer.hpp"
#include <array>
int run(const CeApiV1& api) {
    const auto address=cer::resolve(api,"fixture_value");
    const auto initial=cer::read<std::int32_t>(api,address);
    const auto text=std::to_string(initial);
    CeScanSpec spec{};
    spec.value_type=CE_I32; spec.mode=CE_EXACT;
    spec.start=address; spec.end=address+4;
    spec.value=reinterpret_cast<const std::uint8_t*>(text.data()); spec.value_length=text.size();
    std::uint64_t scan=0;
    const auto first=api.scan_begin(api.context,&spec,&scan); cer::check(first);
    if(first.transferred!=1) return 10;
    std::uint64_t found=0;
    const auto page=api.scan_page(api.context,scan,0,&found,1); cer::check(page);
    if(page.transferred!=1 || found!=address) return 11;
    auto value=initial+1;
    std::array<CeRequest,2> requests{{{address,reinterpret_cast<std::uint8_t*>(&value),4,{}},{0,reinterpret_cast<std::uint8_t*>(&value),4,{}}}};
    cer::check(api.write_many(api.context,requests.data(),requests.size()));
    cer::check(requests[0].status);
    if(requests[1].status.code==0) return 12;
    spec.mode=CE_CHANGED; spec.value=nullptr; spec.value_length=0;
    std::uint64_t count=0; cer::check(api.scan_next(api.context,scan,&spec,&count));
    if(count!=1) return 13;
    cer::check(api.scan_close(api.context,scan));
    cer::check(api.read_many(api.context,requests.data(),requests.size()));
    cer::check(requests[0].status);
    if(requests[1].status.code==0 || value!=initial+1) return 14;
    return 0;
}
CER_ENTRY(run)
