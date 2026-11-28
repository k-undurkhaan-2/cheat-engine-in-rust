#include "cer.hpp"
#include <array>
#include <chrono>
#include <Windows.h>
int run(const CeApiV1& api) {
    LARGE_INTEGER entry{}, frequency{};
    if (!QueryPerformanceCounter(&entry) || !QueryPerformanceFrequency(&frequency)) return 1;
    cer::log(api,"{\"event\":\"entry\",\"counter\":"+std::to_string(entry.QuadPart)+",\"frequency\":"+std::to_string(frequency.QuadPart)+"}");
    const auto base=cer::resolve(api,"benchmark_base");
    constexpr std::uint64_t iterations=10000;
    for(const std::uint64_t batch : {1ULL,16ULL,256ULL}) {
        std::array<std::uint64_t,256> values{};
        std::array<CeRequest,256> requests{};
        for(std::uint64_t i=0;i<batch;++i) requests[i]={base+i*8,reinterpret_cast<std::uint8_t*>(&values[i]),8,{}};
        const auto start=std::chrono::steady_clock::now();
        const auto count=iterations/batch;
        for(std::uint64_t i=0;i<count;++i) {
            if(api.should_stop(api.context)) return 2;
            if(batch==1) cer::check(api.read(api.context,base,reinterpret_cast<std::uint8_t*>(&values[0]),8));
            else { cer::check(api.read_many(api.context,requests.data(),batch)); for(std::uint64_t j=0;j<batch;++j) cer::check(requests[j].status); }
        }
        const double seconds=std::chrono::duration<double>(std::chrono::steady_clock::now()-start).count();
        cer::log(api,"{\"batch\":"+std::to_string(batch)+",\"calls\":"+std::to_string(count)+",\"reads\":"+std::to_string(count*batch)+",\"seconds\":"+std::to_string(seconds)+"}");
    }
    return 0;
}
CER_ENTRY(run)
