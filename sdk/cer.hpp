#pragma once
#include <cstdint>
#include <cstring>
#include <exception>
#include <stdexcept>
#include <string>
#include <type_traits>
#include <vector>

struct CeStatus { std::int32_t code; std::uint32_t win32; std::uint64_t transferred; };
struct CeRequest { std::uint64_t address; std::uint8_t* buffer; std::uint64_t length; CeStatus status; };
enum CeValueType : std::uint32_t { CE_U8,CE_I8,CE_U16,CE_I16,CE_U32,CE_I32,CE_U64,CE_I64,CE_F32,CE_F64,CE_UTF8,CE_UTF16,CE_BYTES };
enum CeScanMode : std::uint32_t { CE_EXACT,CE_RANGE,CE_UNKNOWN,CE_CHANGED,CE_UNCHANGED,CE_INCREASED,CE_DECREASED };
struct CeScanSpec {
    std::uint32_t value_type, mode;
    std::uint64_t start, end;
    std::uint32_t alignment, workers;
    double epsilon;
    const std::uint8_t* value; std::uint64_t value_length;
    const std::uint8_t* upper; std::uint64_t upper_length;
};
struct CeApiV1 {
    std::uint32_t abi_version,struct_size; void* context; std::uint32_t pointer_width,reserved;
    CeStatus (*read)(void*,std::uint64_t,std::uint8_t*,std::uint64_t);
    CeStatus (*write)(void*,std::uint64_t,const std::uint8_t*,std::uint64_t);
    CeStatus (*read_many)(void*,CeRequest*,std::uint64_t);
    CeStatus (*write_many)(void*,CeRequest*,std::uint64_t);
    CeStatus (*resolve)(void*,const std::uint8_t*,std::uint64_t,std::uint64_t*);
    CeStatus (*scan_begin)(void*,const CeScanSpec*,std::uint64_t*);
    CeStatus (*scan_next)(void*,std::uint64_t,const CeScanSpec*,std::uint64_t*);
    CeStatus (*scan_page)(void*,std::uint64_t,std::uint64_t,std::uint64_t*,std::uint64_t);
    CeStatus (*scan_close)(void*,std::uint64_t);
    std::uint32_t (*should_stop)(void*);
    CeStatus (*log)(void*,const std::uint8_t*,std::uint64_t);
};
struct CeSnapshotSpec {
    std::uint32_t struct_size,reserved;
    const std::uint8_t* request_json;
    std::uint64_t request_length,scan_handle;
};
struct CeSnapshotResult {
    std::uint32_t struct_size,complete;
    std::uint64_t frames_written,total_frames,records,valid_records,matching_records;
};
struct CeApiV2 {
    CeApiV1 base;
    CeStatus (*snapshot_capture)(void*,const CeSnapshotSpec*,CeSnapshotResult*);
};
struct CeControlSpec { std::uint32_t struct_size,request_version; const std::uint8_t* request_json; std::uint64_t request_length; };
struct CeControlResult { std::uint32_t struct_size,reserved; std::uint64_t handle,length; };
struct CeRawPageSpec { std::uint32_t struct_size,reserved; std::uint64_t handle,offset,capacity; std::uint64_t* addresses; std::uint8_t* values; std::uint64_t value_capacity; };
struct CeRawPageResult { std::uint32_t struct_size,width; std::uint64_t count; std::uint32_t value_type,reserved; };
struct CeApiV3 {
    CeApiV2 base;
    CeStatus (*control)(void*,const CeControlSpec*,CeControlResult*);
    CeStatus (*response_read)(void*,std::uint64_t,std::uint64_t,std::uint8_t*,std::uint64_t);
    CeStatus (*response_close)(void*,std::uint64_t);
    CeStatus (*scan_raw_page)(void*,const CeRawPageSpec*,CeRawPageResult*);
};
static_assert(sizeof(CeControlSpec)==24 && sizeof(CeControlResult)==24 && sizeof(CeRawPageSpec)==56 && sizeof(CeRawPageResult)==24 && sizeof(CeApiV3)==152,"CER V3 ABI layout mismatch");
static_assert(sizeof(CeSnapshotSpec)==32 && sizeof(CeSnapshotResult)==48 && sizeof(CeApiV2)==120,"CER V2 ABI layout mismatch");
static_assert(sizeof(void*)==8,"CER native plugins must be built for x64");
static_assert(sizeof(CeStatus)==16 && sizeof(CeScanSpec)==72 && sizeof(CeApiV1)==112,"CER ABI layout mismatch");
namespace cer {
inline void check(CeStatus status) { if(status.code) throw std::runtime_error("CER operation failed: "+std::to_string(status.code)+", Win32="+std::to_string(status.win32)); }
// Each control request executes once. A separate response handle avoids replaying
// mutations when the caller needs to discover the size of a JSON response.
inline std::string control(const CeApiV3& api,const std::string& request) {
    CeControlSpec spec{sizeof(spec),1,reinterpret_cast<const std::uint8_t*>(request.data()),request.size()};
    CeControlResult result{}; result.struct_size=sizeof(result);
    check(api.control(api.base.base.context,&spec,&result));
    try {
        if(result.length>64*1024*1024) throw std::runtime_error("oversized control response");
        std::string text(static_cast<std::size_t>(result.length),'\0');
        auto status=api.response_read(api.base.base.context,result.handle,0,reinterpret_cast<std::uint8_t*>(text.data()),text.size());
        check(status); if(status.transferred!=text.size()) throw std::runtime_error("short control response");
        check(api.response_close(api.base.base.context,result.handle)); return text;
    } catch(...) { api.response_close(api.base.base.context,result.handle); throw; }
}
struct RegionRange { std::uint64_t start,end; };
// The JSON response includes complete, full region boundaries, raw fields and query gaps.
// A successful control call may return complete=false; callers must inspect the response.
inline std::string query_regions(const CeApiV3& api,const std::vector<RegionRange>& ranges) {
    std::string request="{\"operation\":\"regions-query\",\"ranges\":[";
    for(std::size_t i=0;i<ranges.size();++i) {
        if(i) request+=',';
        request+="{\"start\":"+std::to_string(ranges[i].start)+",\"end\":"+std::to_string(ranges[i].end)+"}";
        if(request.size()>16*1024*1024) throw std::runtime_error("oversized region query request");
    }
    return control(api,request+"]}");
}
struct RawScanPage { std::vector<std::uint64_t> addresses; std::vector<std::uint8_t> values; std::uint32_t width,value_type; };
inline RawScanPage raw_scan_page(const CeApiV3& api,std::uint64_t handle,std::uint64_t offset,std::uint64_t count,std::uint32_t width) {
    if(!width || count>100000 || count>64*1024*1024/width) throw std::runtime_error("invalid raw page size");
    RawScanPage page{}; page.addresses.resize(static_cast<std::size_t>(count)); page.values.resize(static_cast<std::size_t>(count*width));
    CeRawPageSpec spec{sizeof(spec),0,handle,offset,count,page.addresses.data(),page.values.data(),page.values.size()};
    CeRawPageResult result{}; result.struct_size=sizeof(result); check(api.scan_raw_page(api.base.base.context,&spec,&result));
    page.addresses.resize(static_cast<std::size_t>(result.count)); page.values.resize(static_cast<std::size_t>(result.count*result.width)); page.width=result.width; page.value_type=result.value_type; return page;
}
inline CeSnapshotResult capture_snapshot(const CeApiV2& api,const std::string& request,std::uint64_t scan_handle=0) {
    CeSnapshotSpec spec{sizeof(CeSnapshotSpec),0,reinterpret_cast<const std::uint8_t*>(request.data()),request.size(),scan_handle};
    CeSnapshotResult result{}; result.struct_size=sizeof(result);
    check(api.snapshot_capture(api.base.context,&spec,&result)); return result;
}
inline void log(const CeApiV1& api,const std::string& text) { check(api.log(api.context,reinterpret_cast<const std::uint8_t*>(text.data()),text.size())); }
inline std::uint64_t resolve(const CeApiV1& api,const std::string& expression) { std::uint64_t result=0; check(api.resolve(api.context,reinterpret_cast<const std::uint8_t*>(expression.data()),expression.size(),&result)); return result; }
template<class T> T read(const CeApiV1& api,std::uint64_t address) { static_assert(std::is_trivially_copyable_v<T>); T value{}; auto status=api.read(api.context,address,reinterpret_cast<std::uint8_t*>(&value),sizeof(T)); check(status); if(status.transferred!=sizeof(T)) throw std::runtime_error("short read"); return value; }
template<class T> void write(const CeApiV1& api,std::uint64_t address,const T& value) { static_assert(std::is_trivially_copyable_v<T>); check(api.write(api.context,address,reinterpret_cast<const std::uint8_t*>(&value),sizeof(T))); }
}
// Define int run(const CeApiV1&), then CER_ENTRY(run). Exceptions never cross the C ABI.
#define CER_ENTRY(function) \
extern "C" __declspec(dllexport) std::uint32_t ce_script_abi_version() noexcept { return 1; } \
extern "C" __declspec(dllexport) int ce_script_main(const CeApiV1* api) noexcept { \
    if(!api || api->abi_version!=1 || api->struct_size<sizeof(CeApiV1)) return -1; \
    try { return function(*api); } \
    catch(const std::exception& e) { api->log(api->context,reinterpret_cast<const std::uint8_t*>(e.what()),std::strlen(e.what())); return -2; } \
    catch(...) { return -3; } \
}

#define CER_ENTRY_V2(function) \
extern "C" __declspec(dllexport) std::uint32_t ce_script_abi_version() noexcept { return 2; } \
extern "C" __declspec(dllexport) int ce_script_main(const CeApiV2* api) noexcept { \
    if(!api || api->base.abi_version!=2 || api->base.struct_size<sizeof(CeApiV2)) return -1; \
    try { return function(*api); } \
    catch(const std::exception& e) { api->base.log(api->base.context,reinterpret_cast<const std::uint8_t*>(e.what()),std::strlen(e.what())); return -2; } \
    catch(...) { return -3; } \
}

#define CER_ENTRY_V3(function) \
extern "C" __declspec(dllexport) std::uint32_t ce_script_abi_version() noexcept { return 3; } \
extern "C" __declspec(dllexport) int ce_script_main(const CeApiV3* api) noexcept { \
    if(!api || api->base.base.abi_version!=3 || api->base.base.struct_size<sizeof(CeApiV3)) return -1; \
    try { return function(*api); } \
    catch(const std::exception& e) { api->base.base.log(api->base.base.context,reinterpret_cast<const std::uint8_t*>(e.what()),std::strlen(e.what())); return -2; } \
    catch(...) { return -3; } \
}
