#include <asmjit/x86.h>
#include <asmtk/asmtk.h>
#include <algorithm>
#include <cstring>
#include <exception>

// This boundary generates bytes only. ASMJIT_NO_JIT removes executable allocation.
extern "C" {
struct CerSymbol {
  const char* name; size_t length; uint64_t address;
  const char* error; size_t error_length;
};
struct CerPosition { size_t input_offset; size_t output_offset; size_t length; };
struct CerAssembly {
  uint8_t* bytes; size_t capacity; size_t length; size_t error_offset;
  char error[256];
  CerPosition* positions; size_t position_capacity; size_t position_count;
};
}
struct Symbols { const CerSymbol* items; size_t count; CerAssembly* result; };
static asmjit::Error ASMJIT_CDECL resolve(asmtk::AsmParser* parser,
    asmjit::Operand* output, const char* name, size_t length) {
  auto* symbols = static_cast<Symbols*>(parser->unknown_symbol_handler_data());
  for (size_t i = 0; i < symbols->count; ++i) {
    const auto& symbol = symbols->items[i];
    if (length == symbol.length && std::memcmp(name, symbol.name, length) == 0) {
      if (symbol.error_length) {
        const size_t size = std::min(symbol.error_length, sizeof(symbols->result->error) - 1);
        std::memcpy(symbols->result->error, symbol.error, size);
        symbols->result->error[size] = 0;
        return asmjit::Error::kInvalidLabel;
      }
      *output = asmjit::imm(symbol.address);
      return asmjit::Error::kOk;
    }
  }
  return asmjit::Error::kOk; // Let AsmTK resolve labels within the input.
}
extern "C" int cer_assemble(unsigned bits, uint64_t base, const char* text,
    size_t length, const CerSymbol* symbols, size_t count, CerAssembly* out) noexcept {
  using namespace asmjit;
  out->length = 0;
  out->error_offset = 0;
  out->error[0] = 0;
  out->position_count = 0;
  try {
    Environment environment;
    environment.init(bits == 32 ? Arch::kX86 : Arch::kX64);
    CodeHolder code;
    Error err = code.init(environment, base);
    if (err == Error::kOk) {
      x86::Assembler assembler(&code);
      asmtk::AsmParser parser(&assembler);
      Symbols table{symbols, count, out};
      parser.set_unknown_symbol_handler(resolve, &table);
      parser.set_input(text, length);
      while (!parser.is_end_of_input()) {
        const size_t before = assembler.offset();
        err = parser.parse_command();
        if (err != Error::kOk) break;
        if (out->position_count == out->position_capacity) { err = Error::kTooLarge; break; }
        out->positions[out->position_count++] = {parser.current_command_offset(), before, assembler.offset() - before};
      }
      out->error_offset = parser.current_command_offset();
      if (err == Error::kOk && code.has_unresolved_fixups())
        err = Error::kInvalidLabel;
      // Never silently turn a rel32 branch into an indirect branch and address table.
      if (err == Error::kOk && code.has_address_table_section())
        err = Error::kInvalidDisplacement;
      if (err == Error::kOk) err = code.flatten();
      if (err == Error::kOk) err = code.relocate_to_base(base);
      if (err == Error::kOk) {
        out->length = code.code_size();
        if (out->length > out->capacity) err = Error::kTooLarge;
        else err = code.copy_flattened_data(out->bytes, out->capacity);
      }
    }
    if (err == Error::kOk) return 0;
    if (!out->error[0])
      std::strncpy(out->error, stringify_error(err), sizeof(out->error) - 1);
  } catch (const std::exception& e) {
    std::strncpy(out->error, e.what(), sizeof(out->error) - 1);
  } catch (...) {
    std::strncpy(out->error, "native assembler exception", sizeof(out->error) - 1);
  }
  out->error[sizeof(out->error) - 1] = 0;
  return 1;
}
