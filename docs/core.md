# Steel Core

Core is a first set of pure Steel modules for Stage 0. The [example program](../examples/core.stl) reads `"id=42"` and returns 42. Build the compiler once with `cargo build --release -p steel-cli`. Rebuild it after changing [Core sources](../library/core), which are embedded at compile time.

```steel
use core::bytes;
use core::num;

fn main() -> i32 {
    let input = "id=42";
    let i = bytes_find(input, 0, 61);
    if i == input.len() { return 1; }
    match parse_i32(input[i + 1..]) {
        I32Result::Value(n) => n,
        _ => 2,
    }
}
```

## Imports

Place `use core::ascii;`, `use core::bytes;`, `use core::utf8;` or `use core::num;` before the first declaration. The parser expands each requested module once into the file's existing namespace. The usual name and type checks apply to the combined program. For example, a local definition of `bytes_next` alongside an import of `core::bytes` is a duplicate definition. Imported types and functions are visible by their unqualified names. This initial design includes every declaration in each selected module, including unused functions. The normal export rules apply.

The accepted module names form a closed list. No source-specified paths are opened. No library module requests capabilities or allocates a heap. Imports cannot recursively expand other imports. `use` remains available as an identifier inside a function. A malformed or unknown import produces `E1006`, and a repeated one produces `E1007`. Source diagnostics retain the original file offsets. A diagnostic inside an embedded module points to its import directive. Check that module directly to locate its internal line.

## Text

Double-quoted UTF-8 literals evaluate to immutable `&[u8]`. Lengths, slicing and offsets are in bytes. For example, `"é".len()` is two. Escapes are `\n`, `\r`, `\t`, `\0`, `\"` and `\\`. Newlines must be escaped. The lexer reports unterminated text as `E0003` and an unknown escape as `E0004`. Each literal is limited to 1024 decoded bytes (`E1008`). Stage 0 builds an array on the current frame, including empty arrays, then borrows it under the existing lifetime checks. Literals have no trailing zero. Slicing may split a multibyte character, so validate arbitrary slices before treating them as Unicode.

## Library reference

| Module | API | Contract |
| --- | --- | --- |
| [ascii](../library/core/ascii.stl) | `ascii_digit`, `ascii_alpha`, `ascii_lower`, `ascii_upper`, `ascii_space`, `ascii_identifier_start`, `ascii_identifier_continue` | Predicates over one byte. Whitespace includes vertical tab. |
| ascii | `ascii_to_lower`, `ascii_to_upper` | Preserve every byte outside the relevant ASCII range. |
| [bytes](../library/core/bytes.stl) | `bytes_get`, `bytes_next` | Return `ByteOption::Some(byte)` or `ByteOption::None`. Only a successful next advances the caller's `ByteCursor.offset`. |
| bytes | `bytes_equal`, `bytes_starts_with`, `bytes_find(data, start, needle)` | Compare byte sequences or return the first position at or after start. A miss returns the length. Equality can return early. |
| [utf8](../library/core/utf8.stl) | `utf8_validate` | `Utf8Result::Valid(count)` counts Unicode scalar values. `Invalid(offset)` identifies the start of the first malformed sequence. |
| utf8 | `utf8_width`, `utf8_space_width` | Return the byte width of a scalar or Unicode whitespace at an offset. Return zero on a miss, invalid input or end. |
| [num](../library/core/num.stl) | `parse_i32` | Accept one optional sign and decimal digits. No whitespace or separators. Return `I32Result::Value`, `Empty`, `Invalid(offset)` or `Overflow(offset)`. A lone sign reports the end position. |
| num | `i32_min`, `i32_max` | Signed extrema. |

The option and result types are concrete enums. Generic collections, growing strings, general module resolution and filesystem APIs remain future work.
