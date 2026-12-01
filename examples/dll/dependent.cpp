extern "C" __declspec(dllimport) int adjacent_value() noexcept;
extern "C" __declspec(dllexport) int with_dependency() noexcept { return adjacent_value(); }
