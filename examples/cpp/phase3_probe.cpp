#include "cer.hpp"
#include <sstream>
#include <iomanip>
#include <filesystem>
#include <chrono>

static std::string hex(std::uint64_t value) { std::ostringstream out; out << std::hex << value; return out.str(); }
static std::uint64_t handle(const std::string& json) {
    const auto at=json.find("\"handle\":");
    if(at==std::string::npos) throw std::runtime_error("missing scan handle");
    return std::stoull(json.substr(at+9));
}
int run(const CeApiV3& api) {
    const auto& base=api.base.base;
    const auto address=cer::resolve(base,"fixture_value");
    const auto original=cer::read<std::uint32_t>(base,address);
    const auto begin=cer::control(api,"{\"operation\":\"scan-begin\",\"value_type\":\"u32\",\"query\":{\"mode\":\"greater-than\",\"value\":\"1\"},\"options\":{\"start\":\"0x"+hex(address)+"\",\"end\":\"0x"+hex(address+4)+"\"}}");
    const auto scan=handle(begin);
    auto page=cer::raw_scan_page(api,scan,0,4,4);
    if(page.addresses.size()!=1 || page.addresses[0]!=address || page.values.size()!=4) throw std::runtime_error("raw page mismatch");
    std::uint32_t saved=0; std::memcpy(&saved,page.values.data(),4);
    if(saved!=original) throw std::runtime_error("raw sample mismatch");
    cer::write(base,address,original+1);
    const auto next=cer::control(api,"{\"operation\":\"scan-next\",\"handle\":"+std::to_string(scan)+",\"query\":{\"mode\":\"increased-by\",\"value\":\"1\"}}");
    if(next.find("\"matches\":1")==std::string::npos) throw std::runtime_error("delta scan mismatch");
    cer::control(api,"{\"operation\":\"scan-stats\",\"handle\":"+std::to_string(scan)+"}");
    cer::check(base.scan_close(base.context,scan));
    cer::write(base,address,original);
    const auto directory=std::filesystem::temp_directory_path() / ("cer-v3-"+std::to_string(std::chrono::steady_clock::now().time_since_epoch().count()));
    std::filesystem::create_directory(directory);
    struct Cleanup { std::filesystem::path path; ~Cleanup(){ std::error_code error; std::filesystem::remove_all(path,error); } } cleanup{directory};
    const auto map=(directory/"map.cerptrmap").generic_string();
    const auto results=(directory/"results.cerptr").generic_string();
    const auto root=cer::resolve(base,"fixture_pointer");
    const auto target=base.pointer_width == 8 ? cer::read<std::uint64_t>(base,root) : cer::read<std::uint32_t>(base,root);
    cer::control(api,"{\"operation\":\"pointer\",\"command\":{\"operation\":\"map\",\"output\":\""+map+"\",\"input\":{\"options\":{\"start\":\"0x"+hex(root)+"\",\"end\":\"0x"+hex(root+base.pointer_width)+"\"}}}}");
    auto paths=cer::control(api,"{\"operation\":\"pointer\",\"command\":{\"operation\":\"scan\",\"input\":{\"map\":\""+map+"\"},\"request\":{\"output\":\""+results+"\",\"target\":\"0x"+hex(target)+"\",\"max_depth\":1,\"max_offset\":0}}}");
    if(paths.find("\"matched\":1")==std::string::npos) throw std::runtime_error("pointer scan mismatch");
    cer::control(api,"{\"operation\":\"pointer\",\"command\":{\"operation\":\"results\",\"directory\":\""+results+"\"}}");
    cer::control(api,"{\"operation\":\"table-export\",\"output\":\""+(directory/"table.ct").generic_string()+"\"}");
    if(!std::filesystem::is_regular_file(directory/"table.ct")) throw std::runtime_error("CT export missing");
    cer::log(base,"ABI V3 scan/raw/stats passed");
    return 0;
}
CER_ENTRY_V3(run)
