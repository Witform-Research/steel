//! Source locations, symbol interning, and diagnostics shared by the compiler.

mod diagnostic;
mod source;
mod symbol;

pub use diagnostic::{Diagnostic, Label, Severity, Suggestion};
pub use source::{FileId, SourceFile, SourceMap, Span};
pub use symbol::{Interner, Symbol};
