#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <cstdint>
#include <cstdio>
#include <cstring>
#include <cwchar>
#define EXPORT extern "C" __declspec(dllexport)

EXPORT std::int32_t answer() noexcept { return 42; }
EXPORT std::int32_t add(std::int32_t a, std::int32_t b) noexcept { return a+b; }
EXPORT std::int64_t sum6(std::int64_t a, std::int64_t b, std::int64_t c, std::int64_t d, std::int64_t e, std::int64_t f) noexcept { return a+b+c+d+e+f; }
EXPORT double mixed(std::int8_t a, std::uint16_t b, float c, double d, std::int64_t e, std::uint64_t f) noexcept { return a+b+c+d+static_cast<double>(e)+static_cast<double>(f); }
#define ECHO(type, name) EXPORT type echo_##name(type v) noexcept { return v; }
ECHO(std::int8_t,i8) ECHO(std::uint8_t,u8) ECHO(std::int16_t,i16) ECHO(std::uint16_t,u16)
ECHO(std::int32_t,i32) ECHO(std::uint32_t,u32) ECHO(std::int64_t,i64) ECHO(std::uint64_t,u64)
ECHO(float,f32) ECHO(double,f64)
EXPORT std::uint64_t utf8_length(const char* text) noexcept { return std::strlen(text); }
EXPORT std::uint64_t utf16_length(const wchar_t* text) noexcept { return std::wcslen(text); }
EXPORT std::int32_t is_null(const void* pointer) noexcept { return pointer==nullptr; }
EXPORT void buffers(const std::uint8_t* input, std::uint32_t input_size, std::uint8_t* output, std::uint32_t output_size, std::uint8_t* inout, std::uint32_t inout_size) noexcept {
    for (std::uint32_t i=0; i<output_size; ++i) output[i]=input_size ? input[i%input_size] : 0;
    for (std::uint32_t i=0; i<inout_size; ++i) inout[i]^=0xff;
}
static volatile LONG counter_value=0;
EXPORT std::int32_t counter() noexcept { return InterlockedIncrement(&counter_value); }
EXPORT std::int32_t delayed_counter(std::uint32_t duration) noexcept { const auto value=counter(); Sleep(duration); return value; }
EXPORT std::uint32_t execution_pid() noexcept { return GetCurrentProcessId(); }
EXPORT std::int32_t sleep_ms(std::uint32_t duration) noexcept { Sleep(duration); return 7; }
EXPORT void streams() noexcept { std::puts("ordinary stdout"); std::fputs("ordinary stderr\n",stderr); std::fflush(nullptr); }
EXPORT void crash() noexcept { RaiseException(0xe0000001,EXCEPTION_NONCONTINUABLE,0,nullptr); }
